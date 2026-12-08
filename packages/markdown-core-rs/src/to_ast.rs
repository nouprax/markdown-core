//! Turn events into the canonical AST.
//!
//! A handler takes the index of an enter event and builds that token's node
//! from the events up to its exit. No handler recurses: the nodes are built
//! in the order their tokens exit, children before parents, and a handler
//! takes each node it holds from those already built, so no depth of the
//! input is depth of the call stack.
//! Positions come from the events alone: a node's span is its token's, from
//! its first byte that is no prefix of the containers around it.

use crate::ast::{
    note_end, Attributes, Bounds, Delimiter, Destination, Dimensions, Flavor, Flow, Kind, Mode,
    Node, Note, Placement, Record, Referent, Status,
};
use crate::construct::formula::Form;
use crate::construct::html_flow;
use crate::construct::raw_lines;
use crate::construct::table::rule_flows;
use crate::event::{Block, Event, Inline, Kind as EventKind, Name, Role, Space};
use crate::session::scope::{Balance, Width};
use crate::session::tree::{
    CloseTail, ContainerFrame, LeafLines, OpenHead, TextHost, TileItem, TileNode,
};
use crate::tokenizer::{Container, FlowState, LexMode, LineLeaf, RowSort, SpanEnds};
use crate::util::{
    character_reference::{decode as decode_character_reference, decode_at},
    classes::{normalize_label, whitespace},
    infer::{filled as infer_filled, list_item_loose, list_loose, table_align},
    properties,
    slice::{label, Position, Slice},
};
use core::str;
use std::collections::HashMap;
use std::sync::Arc;

/// Build the document of `bytes` from its `events`.
pub fn compile(events: &[Event], bytes: &[u8]) -> Node {
    let mut compiler = Compiler::new(events, bytes, true, &[], None);
    compiler.build();
    let content = compiler.block_range(0, events.len());
    let metadata = (0..events.len())
        .find(|index| {
            events[*index].kind == EventKind::Enter && compiler.name(*index) == Name::Frontmatter
        })
        .map(|index| Box::new(compiler.metadata(index)));
    Node::new(
        Kind::Document { metadata, content },
        Bounds::new(0, line_start_before_end(bytes)),
    )
}

/// Build tile-relative top-level content AST nodes for a tile slice.
pub(crate) fn compile_tile(
    events: &[Event],
    bytes: &[u8],
    at_doc_end: bool,
    custom_tokens: &[(usize, usize, String, bool)],
    profile: Option<&crate::session::DialectProfile>,
) -> Vec<Node> {
    let mut compiler = Compiler::new(events, bytes, at_doc_end, custom_tokens, profile);
    compiler.build();
    compiler.block_range(0, events.len())
}

/// Where the document's span ends: before one final line ending.
pub(crate) fn line_start_before_end(bytes: &[u8]) -> usize {
    let mut end = bytes.len();
    if end > 0 && bytes[end - 1] == b'\n' {
        end -= 1;
        if end > 0 && bytes[end - 1] == b'\r' {
            end -= 1;
        }
    } else if end > 0 && bytes[end - 1] == b'\r' {
        end -= 1;
    }
    end
}

#[allow(clippy::struct_excessive_bools)]
struct Compiler<'a> {
    events: &'a [Event],
    bytes: &'a [u8],
    /// `bytes` as text, checked once.
    source: &'a str,
    at_doc_end: bool,
    custom_tokens: &'a [(usize, usize, String, bool)],
    /// What the label that ends at each of these places is looked up as:
    /// one whose start is in the text of a piece before.
    labels: &'a [(usize, String)],
    has_comments: bool,
    has_formulas: bool,
    /// The index of the exit of each enter event.
    exits: Vec<usize>,
    /// The enter of the token around each enter event, `usize::MAX` for
    /// none.
    parents: Vec<usize>,
    /// The nodes built and not yet taken by the node that holds them, by
    /// the index of their enter event.
    built: HashMap<usize, Node>,
    /// The anchors list items take from their first paragraphs, by the
    /// index of the item.
    named: HashMap<usize, String>,
    /// Per event, back through the exits right before it and it: the
    /// first exit of a line ending, `usize::MAX` when an enter comes first.
    breaks: Vec<usize>,
    /// Per event, on through the exits at it and after it: the first event
    /// that is an enter or the exit of a block quote or a definition body,
    /// which blank lines are not in.
    ahead: Vec<usize>,
    /// Container prefixes of continuation lines, with the whitespace before
    /// them: gaps between the runs of the leaves they interrupt. Prefixes
    /// that touch or overlap are one hole, so the holes are apart and in
    /// order.
    holes: Vec<Bounds>,
    /// Whether a table cell's content is being compiled, where `\|` in
    /// code is a pipe.
    cell: bool,
    /// The paragraph whose block identifier is the anchor of the list item around it.
    item_paragraph: Option<usize>,
    /// The anchor that paragraph gives the list item.
    item_anchor: Option<String>,
    /// Exit event indices of containers that remain open past a tile cut.
    cut_exits: Vec<bool>,
    /// Whether the line goes on after the end of the bytes: a tile was cut
    /// in it, and the whitespace before the cut is content.
    cut_line: bool,
    /// Where the raw text starts that goes on from before the input, and
    /// what it is; and where the raw text starts that goes on after the
    /// input.
    shares: (Option<(usize, LexMode)>, Option<usize>),
    /// Whether the input starts in a line.
    cut_start: bool,
}

/// Text read in an inline content list and not yet a node.
struct Draft {
    start: usize,
    end: usize,
    literal: String,
    /// How many bytes at the end of `literal` are spaces and tabs as written.
    tail: usize,
}

/// Whether `name` is a container prefix of a continuation line.
fn prefix(name: Name) -> bool {
    matches!(name, Name::BlockQuotePrefix | Name::ContainerIndent)
}

/// Whether `name` is whitespace between blocks rather than content.
fn between(name: Name) -> bool {
    matches!(
        name,
        Name::LineEnding | Name::BlankLineEnding | Name::SpaceOrTab
    ) || prefix(name)
}

impl<'a> Compiler<'a> {
    fn new(
        events: &'a [Event],
        bytes: &'a [u8],
        at_doc_end: bool,
        custom_tokens: &'a [(usize, usize, String, bool)],
        profile: Option<&crate::session::DialectProfile>,
    ) -> Compiler<'a> {
        use crate::session::profile::Feature;
        let has_comments = profile.is_none_or(|p| p.has(Feature::Comments));
        let has_formulas = profile.is_none_or(|p| p.has(Feature::Formulas));
        let mut exits = vec![0; events.len()];
        let mut parents = vec![usize::MAX; events.len()];
        let mut stack: Vec<usize> = vec![];
        let mut holes = vec![];
        for (index, event) in events.iter().enumerate() {
            match event.kind {
                EventKind::Enter => {
                    parents[index] = stack.last().copied().unwrap_or(usize::MAX);
                    stack.push(index);
                }
                EventKind::Exit => {
                    let enter = stack.pop().expect("expected an enter for each exit");
                    exits[enter] = index;
                    if prefix(event.name) {
                        holes.push(Bounds::new(events[enter].point.index, event.point.index));
                    }
                }
            }
        }
        // The run of whitespace read last, from its start: the prefixes of a
        // line under many containers are in one run, read once.
        let mut known = (0, 0);
        for hole in &mut holes {
            let mut start = hole.start;
            let mut end = hole.start;
            while start > 0 && matches!(bytes[start - 1], b' ' | b'\t') {
                if known.0 < start && start <= known.1 {
                    // Whitespace back to where the known run starts.
                    start = known.0;
                    end = end.max(known.1);
                    break;
                }
                start -= 1;
            }
            known = (start, end);
            hole.start = start;
        }
        holes.sort_by_key(|hole: &Bounds| hole.start);
        let mut merged: Vec<Bounds> = Vec::with_capacity(holes.len());
        for hole in holes {
            match merged.last_mut() {
                Some(last) if hole.start <= last.end => last.end = last.end.max(hole.end),
                _ => merged.push(hole),
            }
        }
        let holes = merged;
        let mut breaks = vec![usize::MAX; events.len()];
        for (index, event) in events.iter().enumerate() {
            if event.kind == EventKind::Exit {
                breaks[index] = if event.name == Name::LineEnding {
                    index
                } else if index > 0 {
                    breaks[index - 1]
                } else {
                    usize::MAX
                };
            }
        }
        let mut ahead = vec![events.len(); events.len()];
        for index in (0..events.len()).rev() {
            let event = &events[index];
            ahead[index] = if event.kind == EventKind::Exit
                && !matches!(event.name, Name::BlockQuote | Name::DefinitionBody)
            {
                ahead.get(index + 1).copied().unwrap_or(events.len())
            } else {
                index
            };
        }
        Compiler {
            events,
            bytes,
            source: str::from_utf8(bytes).expect("expected text"),
            at_doc_end,
            custom_tokens,
            labels: &[],
            has_comments,
            has_formulas,
            exits,
            parents,
            built: HashMap::new(),
            named: HashMap::new(),
            breaks,
            ahead,
            holes,
            cell: false,
            item_paragraph: None,
            item_anchor: None,
            cut_exits: Vec::new(),
            cut_line: false,
            shares: (None, None),
            cut_start: false,
        }
    }

    /// Build every block and inline node in the order its token exits,
    /// children before parents, each with the context the tokens around it
    /// give: whether it is in a table cell's content.
    fn build(&mut self) {
        self.build_filtered(&[]);
    }

    fn build_filtered(&mut self, skip_enters: &[bool]) {
        let mut stack: Vec<(usize, bool)> = vec![];
        let mut cell = false;
        for index in 0..self.events.len() {
            if self.events[index].kind == EventKind::Enter {
                stack.push((index, cell));
                if self.name(index) == Name::TableCellText {
                    cell = true;
                }
                continue;
            }
            let (enter, outer) = stack.pop().expect("expected an enter for each exit");
            cell = outer;
            self.cell = cell;
            if enter < skip_enters.len() && skip_enters[enter] {
                continue;
            }
            let node = match self.name(enter).role() {
                Role::Block(_) => self.block_node(enter),
                Role::Inline(_) => self.inline_node(enter),
                Role::Space(_) | Role::Part => None,
            };
            if let Some(node) = node {
                self.built.insert(enter, node);
            }
        }
        self.cell = false;
    }

    fn name(&self, index: usize) -> Name {
        self.events[index].name
    }

    fn start(&self, index: usize) -> usize {
        self.events[index].point.index
    }

    fn end(&self, index: usize) -> usize {
        self.events[self.exits[index]].point.index
    }

    /// Where the token at `index` stops: its end, before the line ending
    /// it takes with it at the end of the input, as an unclosed fence does,
    /// since no line follows that line ending.
    ///
    /// A token that ends where an empty line it holds starts ends past that
    /// line's container prefix, which is on the line.
    fn stop(&self, index: usize) -> usize {
        let end = self.end(index);
        // The line ending, if any, among the exits right before the exit of
        // the token, in it.
        let at = self.breaks[self.exits[index] - 1];
        if at != usize::MAX && at > index {
            if self.at_doc_end && end == self.bytes.len() {
                return self.events[at - 1].point.index;
            }
            if self.events[at].point.index == end {
                // Past each prefix of the line, which touch or overlap
                // (a hole takes the whitespace before it).
                let hole = self.holes.partition_point(|hole| hole.end <= end);
                if let Some(hole) = self.holes.get(hole) {
                    if hole.start <= end && hole.end > end {
                        return hole.end;
                    }
                }
            }
        }
        end
    }

    /// Whether the token at `index`, whose last line starts at `start`
    /// after a line ending, holds that line when it is empty: it goes on
    /// past its start, or the input does.
    fn holds_line(&self, index: usize, start: usize) -> bool {
        let end = self.end(index);
        end > start || !self.at_doc_end || end < self.bytes.len()
    }

    fn slice(&self, start: usize, end: usize) -> &'a str {
        &self.source[start..end]
    }

    fn text(&self, index: usize) -> &'a str {
        self.slice(self.start(index), self.end(index))
    }

    /// The label the token at `index` holds, normalized: all of a label
    /// that starts in the text of a piece before, which the text that
    /// ends it tells.
    fn label(&self, index: usize) -> String {
        let end = self.end(index);
        match self.labels.iter().find(|(at, _)| *at == end) {
            Some((_, id)) => id.clone(),
            None => normalize_label(&label(self.bytes, self.events, index, self.exits[index])),
        }
    }

    /// The text of the token at `index`, the columns of a tab it starts or
    /// ends inside written as spaces.
    fn value(&self, index: usize) -> String {
        Slice::from_position(
            self.bytes,
            &Position::from_exit_event(self.events, self.exits[index]),
        )
        .serialize()
    }

    /// The span of the leaf `start..end`: from its first byte that is no
    /// prefix of the containers around it.
    fn span(&self, start: usize, end: usize) -> Bounds {
        let end = end.max(start);
        let mut from = start;
        let first = self.holes.partition_point(|hole| hole.end <= from);
        for hole in &self.holes[first..] {
            if hole.start > from {
                break;
            }
            from = hole.end.min(end);
        }
        Bounds::new(from, end)
    }

    /// The span of the container `start..end`, which holds the prefixes of
    /// its lines.
    fn whole(start: usize, end: usize) -> Bounds {
        Bounds::new(start, end.max(start))
    }

    /// The enter indices of the tokens directly in `from..to`.
    fn children(&self, from: usize, to: usize) -> Vec<usize> {
        let mut index = from;
        let mut list = vec![];
        while index < to {
            if self.events[index].kind == EventKind::Enter {
                list.push(index);
                index = self.exits[index] + 1;
            } else {
                index += 1;
            }
        }
        list
    }

    fn inside(&self, index: usize) -> Vec<usize> {
        self.children(index + 1, self.exits[index])
    }

    /// The first token directly in `index` named `name`.
    fn child(&self, index: usize, name: Name) -> Option<usize> {
        self.inside(index)
            .into_iter()
            .find(|child| self.name(*child) == name)
    }

    /// Where the token at `index` starts, past its leading whitespace.
    fn lead(&self, index: usize) -> usize {
        self.skip(self.start(index), self.end(index))
    }

    /// `at` past the spaces and tabs from it, up to `end`.
    fn skip(&self, mut at: usize, end: usize) -> usize {
        while at < end && matches!(self.bytes[at], b' ' | b'\t') {
            at += 1;
        }
        at
    }

    /// Where the content of the token at `index` ends, before its trailing
    /// line endings, blank lines and whitespace.
    fn last(&self, index: usize) -> (usize, usize) {
        let mut found = None;
        for child in self.inside(index) {
            if !between(self.name(child)) {
                found = Some(child);
            }
        }
        match found {
            Some(child) => (self.exits[child], self.stop(child)),
            None => (index, self.start(index)),
        }
    }

    /// Where the blank lines after event `from` end, when any follow before
    /// the next content: at the start of the last one's line ending.
    fn is_cut_exit(&self, index: usize) -> bool {
        self.cut_exits.get(index).copied().unwrap_or(false)
    }

    fn blank_tail(&self, from: usize) -> Option<usize> {
        let mut index = from + 1;
        let mut found = None;
        while index < self.events.len() {
            let event = &self.events[index];
            if event.kind == EventKind::Exit {
                // A blank line ends a block quote or a definition body: it
                // is not inside it, nor is the whitespace before the end of
                // a body.
                if event.name == Name::DefinitionBody {
                    if self.is_cut_exit(index) {
                        index += 1;
                        continue;
                    }
                    return None;
                }
                if event.name == Name::BlockQuote {
                    if self.is_cut_exit(index) {
                        index += 1;
                        continue;
                    }
                    break;
                }
                index = self.ahead[index];
                continue;
            }
            match event.name {
                Name::BlankLineEnding => {
                    found = Some(event.point.index);
                    index = self.exits[index] + 1;
                }
                // So does the whitespace of a line that holds nothing else:
                // at the end of the input, with no line ending after it, or
                // after the prefixes of the containers that go on.
                Name::SpaceOrTab | Name::ContainerIndent
                    if line_stop(self.bytes, self.end(index)) == self.end(index) =>
                {
                    found = Some(self.end(index));
                    index = self.exits[index] + 1;
                }
                // And a last line in a block quote that holds only its
                // prefix and whitespace: the block goes on to the line's end.
                Name::BlockQuotePrefix
                    if (self.at_doc_end
                        && line_end(self.bytes, self.end(index)) == self.bytes.len())
                        || self.quote_last(index) =>
                {
                    found = Some(line_stop(self.bytes, self.end(index)));
                    index = self.exits[index] + 1;
                }
                name if between(name) => index = self.exits[index] + 1,
                _ => break,
            }
        }
        found
    }

    /// Whether the block quote prefix at `index` holds its line alone and
    /// the quote ends after it.
    fn quote_last(&self, index: usize) -> bool {
        let mut at = self.exits[index] + 1;
        while at < self.events.len() {
            let event = &self.events[at];
            if event.kind == EventKind::Exit {
                if event.name == Name::BlockQuote {
                    return !self.is_cut_exit(at);
                }
                at += 1;
            } else if event.name == Name::SpaceOrTab {
                at = self.exits[at] + 1;
            } else {
                return false;
            }
        }
        false
    }

    // Blocks.

    fn block_range(&mut self, from: usize, to: usize) -> Vec<Node> {
        let mut nodes = vec![];
        for index in self.children(from, to) {
            if self.name(index) == Name::BlockIdentifierLine {
                if let Some(node) = self.anchor_line(index, nodes.last_mut()) {
                    nodes.push(node);
                }
                continue;
            }
            if let Some(node) = self.block(index) {
                nodes.push(node);
            }
        }
        nodes
    }

    /// The metadata of the properties envelope at `index`, which starts
    /// the document: the lines between its fences, decoded; its scope
    /// ends after the closing fence.
    fn metadata(&self, index: usize) -> Node {
        let lines = self.fenced_literal(index, Name::FrontmatterFence, Name::FrontmatterChunk);
        Node::new(
            metadata_whole(&lines),
            Bounds::new(self.start(index), self.end(index)),
        )
    }

    /// The blocks inside the container at `index`.
    fn block_content(&mut self, index: usize) -> Vec<Node> {
        self.block_range(index + 1, self.exits[index])
    }

    /// The block at `index`: the node built for it.
    fn block(&mut self, index: usize) -> Option<Node> {
        match self.built.remove(&index) {
            Some(node) => Some(node),
            None => self.block_node(index),
        }
    }

    fn block_node(&mut self, index: usize) -> Option<Node> {
        let block = match self.name(index).role() {
            Role::Block(block) => block,
            Role::Inline(_) | Role::Space(_) | Role::Part => return None,
        };
        let node = match block {
            Block::Paragraph => self.paragraph(index),
            Block::HeadingAtx => {
                let level = self
                    .child(index, Name::HeadingAtxSequence)
                    .map_or(1, |sequence| self.text(sequence).len());
                let content = match self.child(index, Name::HeadingAtxText) {
                    Some(text) => self.line_content(text),
                    None => vec![],
                };
                Node::new(
                    Kind::Heading {
                        level: u8::try_from(level).unwrap_or(6),
                        content,
                    },
                    self.span(self.lead(index), self.end(index)),
                )
            }
            Block::HeadingSetext => {
                let level = match self.child(index, Name::HeadingSetextUnderline) {
                    Some(underline) if self.text(underline).contains('-') => 2,
                    _ => 1,
                };
                let content = match self.child(index, Name::HeadingSetextText) {
                    Some(text) => self.content(text),
                    None => vec![],
                };
                Node::new(
                    Kind::Heading { level, content },
                    self.span(self.lead(index), self.end(index)),
                )
            }
            Block::ThematicBreak => {
                let end = self
                    .blank_tail(self.exits[index])
                    .unwrap_or_else(|| self.end(index));
                Node::new(Kind::ThematicBreak, self.span(self.lead(index), end))
            }
            Block::CodeIndented => self.code_block_indented(index),
            Block::CodeFenced => self.code_block_fenced(index),
            Block::Comment => Node::new(
                Kind::Comment {
                    literal: self.fenced_literal(index, Name::CommentFence, Name::CommentChunk),
                },
                self.span(self.lead(index), self.stop(index)),
            ),
            Block::HtmlFlow => {
                let literal =
                    self.literal_lines(index, &[Name::HtmlFlowData, Name::HtmlCommentSequence]);
                let kind = match html_flow::comment(&literal) {
                    Some((open, close)) if self.has_comments => Kind::Comment {
                        literal: literal[open.end..close.start].to_string(),
                    },
                    _ => Kind::HtmlBlock { literal },
                };
                Node::new(kind, self.span(self.lead(index), self.stop(index)))
            }
            Block::Quote => {
                let runs = Self::whole(self.lead(index), self.stop(index));
                let content = self.block_content(index);
                let header = self.child(index, Name::Callout);
                let (variant, collapsed, title) = match header {
                    Some(header) => self.callout(header),
                    None => (None, None, None),
                };
                let mut node = Node::new(
                    Kind::Callout {
                        variant,
                        collapsed,
                        title,
                        content,
                    },
                    runs,
                );
                // Attributes end the header’s line.
                if let Some(attributes) =
                    header.and_then(|header| self.child(header, Name::Attributes))
                {
                    self.attributes(attributes, &mut node);
                }
                node
            }
            Block::List => self.list(index),
            Block::DefinitionList => self.definition_list(index),
            Block::Definition => self.reference(index),
            Block::Table => self.table(index),
            Block::DirectiveLeaf => {
                let (name, label) = self.directive_head(index);
                Node::new(
                    Kind::DirectiveBlock {
                        name,
                        label,
                        content: vec![],
                    },
                    self.span(self.lead(index), self.end(index)),
                )
            }
            Block::DirectiveContainer => {
                let fence = self
                    .child(index, Name::DirectiveContainerFence)
                    .filter(|f| self.child(*f, Name::DirectiveNameText).is_some());
                let (name, label) =
                    fence.map_or((String::new(), None), |fence| self.directive_head(fence));
                // An unclosed one runs to the end of the input, its blank
                // lines at the end included; a closed one ends at its
                // closing fence.
                let has_close_fence = self.inside(index).into_iter().any(|child| {
                    self.name(child) == Name::DirectiveContainerFence
                        && self.child(child, Name::DirectiveNameText).is_none()
                });
                let end = if has_close_fence {
                    self.last(index).1
                } else {
                    self.stop(index)
                };
                let runs = Self::whole(self.lead(index), end);
                let content = self.block_content(index);
                let mut node = Node::new(
                    Kind::DirectiveBlock {
                        name,
                        label,
                        content,
                    },
                    runs,
                );
                if let Some(fence) = fence {
                    if let Some(attributes) = self.child(fence, Name::Attributes) {
                        self.attributes(attributes, &mut node);
                    }
                }
                node
            }
            Block::Footnote => {
                let label = self
                    .child(index, Name::FootnoteDefinitionPrefix)
                    .and_then(|prefix| self.child(prefix, Name::FootnoteDefinitionLabel))
                    .and_then(|label| self.child(label, Name::FootnoteDefinitionLabelText))
                    .map(|string| self.label(string));
                let runs = Self::whole(self.lead(index), self.note_end(index));
                let content = self.block_content(index);
                Node::new(Kind::Footnote { label, content }, runs)
            }
            Block::Formula => {
                let literal = self.fenced_literal(index, Name::FormulaFence, Name::FormulaChunk);
                Node::new(
                    Kind::FormulaBlock {
                        literal: literal.trim_matches(WHITESPACE).to_string(),
                    },
                    self.span(self.lead(index), self.stop(index)),
                )
            }
            // Frontmatter is the document’s metadata (`metadata`); an
            // identifier line goes with the block before it, by
            // `block_range`.
            Block::Frontmatter | Block::Identifier => return None,
        };
        let mut node = node;
        if let Some(attributes) = self.child(index, Name::Attributes) {
            self.attributes(attributes, &mut node);
        }
        Some(node)
    }

    /// The identifier line at `index`: it names `owner`, a list, callout
    /// or table without a name and after a blank line, and its source then
    /// ends with the line; otherwise it is a paragraph of its text.
    fn anchor_line(&mut self, index: usize, owner: Option<&mut Node>) -> Option<Node> {
        let identifier = self.child(index, Name::BlockIdentifier)?;
        let text = self.text(identifier);
        let (start, end) = (self.start(identifier), self.end(identifier));
        let runs = self.span(start, end);
        // The line the item starts on names the item: it is an empty
        // paragraph, over the line.
        if self.item_paragraph == Some(index) {
            self.item_paragraph = None;
            self.item_anchor = Some(text[1..text.len() - 1].to_string());
            return Some(Node::new(
                Kind::Paragraph { content: vec![] },
                self.span(start, self.end(index)),
            ));
        }
        if let Some(owner) = owner {
            let trailed = matches!(
                owner.kind,
                Kind::List { .. } | Kind::Callout { .. } | Kind::Table { .. }
            );
            if trailed && owner.anchor.is_none() && self.blank_before(start) {
                owner.anchor = Some(text[1..text.len() - 1].to_string());
                // The span goes on to the end of the identifier.
                owner.span.end = end.max(owner.span.start);
                return None;
            }
        }
        // A paragraph of the identifier's text; as a paragraph's line does,
        // the paragraph goes on over the spaces and tabs after it.
        Some(Node::new(
            Kind::Paragraph {
                content: vec![Node::new(
                    Kind::Text {
                        literal: text.to_string(),
                    },
                    runs,
                )],
            },
            self.span(start, self.end(index)),
        ))
    }

    /// Whether the line before the one of `at` is blank, its container
    /// markers aside: no more quote markers than the line of `at` has, so
    /// the marker of a quote that ends there is not one of them.
    fn blank_before(&self, at: usize) -> bool {
        let mut index = at;
        let mut quotes = 0;
        while index > 0 && !matches!(self.bytes[index - 1], b'\n' | b'\r') {
            index -= 1;
            quotes += usize::from(self.bytes[index] == b'>');
        }
        if index == 0 {
            return false;
        }
        index -= 1;
        if index > 0 && self.bytes[index] == b'\n' && self.bytes[index - 1] == b'\r' {
            index -= 1;
        }
        while index > 0 && !matches!(self.bytes[index - 1], b'\n' | b'\r') {
            index -= 1;
            match self.bytes[index] {
                b' ' | b'\t' | b'\r' => {}
                b'>' if quotes > 0 => quotes -= 1,
                _ => return false,
            }
        }
        true
    }

    fn paragraph(&mut self, index: usize) -> Node {
        let start = self.start(index);
        let from = index + 1;
        let whole = !(self.cut_line && self.end(index) == self.bytes.len());
        let mut content = self.content_range(from, self.exits[index], whole);
        let mut anchor = None;
        if let Some(identifier) = self.child(index, Name::BlockIdentifier) {
            let text = self.text(identifier);
            let id = text[1..text.len() - 1].to_string();
            let item = self.parents[index];
            if item != usize::MAX
                && self.name(item) == Name::ListItem
                && self.item_first(item) == Some(index)
            {
                self.named.insert(item, id);
            } else if self.children(from, self.exits[index]).iter().all(|child| {
                matches!(
                    self.name(*child),
                    Name::BlockIdentifier | Name::BlockIdentifierTail
                )
            }) {
                // An identifier alone names no paragraph: it is text.
                content.push(Node::new(
                    Kind::Text {
                        literal: text.to_string(),
                    },
                    self.span(self.start(identifier), self.end(identifier)),
                ));
            } else {
                anchor = Some(id);
            }
        }
        let mut node = Node::new(
            Kind::Paragraph { content },
            self.span(self.skip(start, self.end(index)), self.end(index)),
        );
        node.anchor = anchor;
        node
    }

    /// The variant, fold, and title of the callout header at `index`: no
    /// title where the tile ends in it, which is then in lines of its own
    /// ([`Self::title_lines`]).
    fn callout(&mut self, index: usize) -> (Option<String>, Option<bool>, Option<Vec<Node>>) {
        let variant = self
            .child(index, Name::CalloutVariant)
            .map(|part| self.text(part).to_string());
        let collapsed = self
            .child(index, Name::CalloutFold)
            .map(|part| self.text(part) == "-");
        let cut = self.cut_line && self.end(index) == self.bytes.len();
        let title = self
            .child(index, Name::CalloutTitle)
            .filter(|_| !cut)
            .map(|part| self.content(part))
            .filter(|nodes| !nodes.is_empty());
        (variant, collapsed, title)
    }

    /// The lines that the tile holds of the title of the callout header
    /// at `index`, which the tile starts or ends in: the node of their
    /// text, with the attributes that end the line where the tile has
    /// them.
    fn title_lines(&mut self, index: usize) -> Node {
        let title = self.child(index, Name::CalloutTitle);
        let content = title.map_or_else(Vec::new, |part| self.line_content(part));
        let start = title.map_or(self.start(index), |part| self.start(part));
        let mut node = Node::new(
            Kind::Paragraph { content },
            self.span(start, self.end(index)),
        );
        if let Some(attributes) = self.child(index, Name::Attributes) {
            self.attributes(attributes, &mut node);
        }
        node
    }

    fn literal_lines(&self, index: usize, data: &[Name]) -> String {
        let mut literal = String::new();
        let mut line = String::new();
        let mut open = false;
        let mut start = None;
        for child in self.inside(index) {
            let name = self.name(child);
            if data.contains(&name) {
                line.push_str(&self.value(child));
                open = true;
            } else if name == Name::LineEnding {
                literal.push_str(&line);
                literal.push('\n');
                line.clear();
                open = false;
                start = Some(self.end(child));
            }
        }
        // An empty last line is a line when the token holds it.
        if open || start.is_some_and(|start| self.holds_line(index, start)) {
            literal.push_str(&line);
            literal.push('\n');
        }
        literal
    }

    fn code_block_indented(&self, index: usize) -> Node {
        let (mut node, lines) = self.indented_lines(index, false, false);
        if let Kind::CodeBlock { literal, .. } = &mut node.kind {
            *literal = lines;
        }
        node
    }

    /// The code (indented) at `index`, of the lines that the text holds
    /// of it: it is `resumed` from lines before the text, and `open` to
    /// lines after it. The node holds no line of them.
    fn indented_lines(&self, index: usize, resumed: bool, open: bool) -> (Node, String) {
        let mut literal = String::new();
        let mut ended = false;
        for child in self.inside(index) {
            let name = self.name(child);
            if name == Name::CodeFlowChunk {
                literal.push_str(&self.value(child));
                ended = false;
            } else if name == Name::LineEnding {
                literal.push('\n');
                ended = true;
            }
        }
        // Where more lines are after, the text ends in a line of the code
        // or with its line ending.
        if !open {
            if !ended {
                literal.push('\n');
            }
            // Blank lines at the end are not the code's: the first line
            // here is one of it, or the rest of one.
            while literal.ends_with('\n') {
                let body = &literal[..literal.len() - 1];
                let line = body.rfind('\n').map_or(0, |at| at + 1);
                let first = if resumed { line == 0 } else { body.is_empty() };
                if body[line..]
                    .bytes()
                    .all(|byte| matches!(byte, b' ' | b'\t'))
                    && !first
                {
                    literal.truncate(line);
                } else {
                    break;
                }
            }
        }
        let end = if open {
            self.end(index)
        } else {
            self.blank_tail(self.exits[index])
                .unwrap_or_else(|| self.end(index))
        };
        let node = Node::new(
            Kind::CodeBlock {
                info: None,
                language: None,
                literal: String::new(),
                fenced: false,
                closed: true,
            },
            // The code starts in the byte holding its first column past
            // the indent.
            self.span(
                self.inside(index)
                    .first()
                    .filter(|first| self.name(**first) == Name::SpaceOrTab)
                    .map_or(self.start(index), |first| self.end(*first)),
                end,
            ),
        );
        (node, literal)
    }

    fn code_fence_head(
        &self,
        index: usize,
    ) -> (
        Option<String>,
        Option<String>,
        bool,
        Option<String>,
        Attributes,
    ) {
        let mut info = None;
        if let Some(open) = self.child(index, Name::CodeFencedFence) {
            let parts: Vec<usize> = self
                .inside(open)
                .into_iter()
                .filter(|child| {
                    matches!(
                        self.name(*child),
                        Name::CodeFencedFenceInfo | Name::CodeFencedFenceMeta
                    )
                })
                .collect();
            if let (Some(first), Some(last)) = (parts.first(), parts.last()) {
                // Attributes after the info take the spaces before them:
                // the written ones, as the string is trimmed before it is
                // decoded (CommonMark 4.5).
                let written = &self.bytes[self.start(*first)..self.end(*last)];
                let spaces = written.len()
                    - written
                        .iter()
                        .rposition(|byte| !matches!(byte, b' ' | b'\t'))
                        .map_or(0, |at| at + 1);
                let mut string = self.string(*first, self.exits[*last] + 1);
                string.truncate(string.len() - spaces);
                info = Some(string);
            }
        }
        let language = info.as_ref().and_then(|info| {
            info.trim_start_matches([' ', '\t'])
                .split([' ', '\t'])
                .next()
                .filter(|word| !word.is_empty())
                .map(str::to_string)
        });
        let is_formula = self.has_formulas
            && info.as_deref().map(|info| info.trim_matches(WHITESPACE)) == Some("formula");
        let mut holder = Node::new(Kind::ThematicBreak, Bounds::new(0, 0));
        if !is_formula {
            if let Some(attributes) = self
                .child(index, Name::CodeFencedFence)
                .and_then(|open| self.child(open, Name::Attributes))
            {
                self.attributes(attributes, &mut holder);
            }
        }
        (
            info,
            language,
            is_formula,
            core::mem::take(&mut holder.anchor),
            core::mem::take(&mut holder.attributes),
        )
    }

    fn code_block_fenced(&self, index: usize) -> Node {
        let (info, language, is_formula, anchor, attributes) = self.code_fence_head(index);
        let closed = self
            .inside(index)
            .into_iter()
            .filter(|child| self.name(*child) == Name::CodeFencedFence)
            .count()
            > 1;
        let literal = self.fenced_literal(index, Name::CodeFencedFence, Name::CodeFlowChunk);
        let runs = self.span(self.lead(index), self.stop(index));
        if is_formula {
            return Node::new(
                Kind::FormulaBlock {
                    literal: literal.trim_matches(WHITESPACE).to_string(),
                },
                runs,
            );
        }
        let mut node = Node::new(
            Kind::CodeBlock {
                info,
                language,
                literal,
                fenced: true,
                closed,
            },
            runs,
        );
        node.anchor = anchor;
        node.attributes = attributes;
        node
    }

    /// The literal of a fenced block: each line between its fences, with a
    /// line feed.
    fn fenced_literal(&self, index: usize, fence: Name, chunk: Name) -> String {
        self.fenced_literal_inner(index, fence, chunk, false, true)
    }

    fn fenced_literal_inner(
        &self,
        index: usize,
        fence: Name,
        chunk: Name,
        resumed: bool,
        finishes: bool,
    ) -> String {
        let mut literal = String::new();
        let mut fences = usize::from(resumed);
        let mut line: Option<String> = resumed.then(String::new);
        let mut start = if resumed { 0 } else { self.end(index) };
        for child in self.inside(index) {
            let name = self.name(child);
            if name == fence {
                fences += 1;
                if fences > 1 {
                    break;
                }
            } else if name == Name::LineEnding {
                if let Some(text) = line.take() {
                    literal.push_str(&text);
                    literal.push('\n');
                }
                line = Some(String::new());
                start = self.end(child);
            } else if name == chunk {
                line.get_or_insert_with(String::new)
                    .push_str(&self.value(child));
            }
        }
        if let Some(text) = line {
            if finishes {
                if !text.is_empty() || (fences < 2 && self.holds_line(index, start)) {
                    literal.push_str(&text);
                    literal.push('\n');
                }
            } else if self.cut_line {
                // The tile ends in the line: the rest of it is after.
                literal.push_str(&text);
            }
        }
        literal
    }

    fn list(&mut self, index: usize) -> Node {
        let loose = list_loose(self.events, &self.exits, index, true);
        let mut items = vec![];
        let mut first = None;
        for child in self.inside(index) {
            if self.name(child) != Name::ListItem {
                continue;
            }
            if items.is_empty() {
                first = Some(child);
            }
            items.push(self.list_item(child));
        }
        let start = items.first().map_or(self.start(index), Node::start);
        let end = items.last().map_or(self.end(index), Node::end).max(
            self.blank_tail(self.exits[index])
                .unwrap_or_else(|| self.stop(index)),
        );
        let prefix = first.and_then(|child| self.child(child, Name::ListItemPrefix));
        let (flavor, start_value, delimiter) =
            match prefix.and_then(|prefix| self.child(prefix, Name::ListItemValue)) {
                Some(value) => {
                    let marker = prefix.and_then(|prefix| self.child(prefix, Name::ListItemMarker));
                    (
                        Flavor::Ordered,
                        Some(self.text(value).parse::<u64>().unwrap_or(1)),
                        Some(match marker.map(|marker| self.bytes[self.start(marker)]) {
                            Some(b')') => Delimiter::Parenthesis,
                            _ => Delimiter::Period,
                        }),
                    )
                }
                None => (Flavor::Bullet, None, None),
            };
        Node::new(
            Kind::List {
                flavor,
                start: start_value,
                delimiter,
                tight: !loose,
                items,
            },
            Self::whole(start, end),
        )
    }

    fn definition_list(&mut self, index: usize) -> Node {
        let mut definitions = vec![];
        for child in self.inside(index) {
            if self.name(child) == Name::DefinitionItem {
                definitions.push(self.definition(child));
            }
        }
        let start = definitions.first().map_or(self.start(index), Node::start);
        let end = definitions.last().map_or(self.end(index), Node::end);
        Node::new(
            Kind::DefinitionList { definitions },
            Self::whole(start, end),
        )
    }

    /// A term with its bodies: compact when no blank line comes between the
    /// term and its first body.
    fn definition(&mut self, index: usize) -> Node {
        let mut term = vec![];
        let mut bodies = vec![];
        let mut compact = true;
        let mut start = self.start(index);
        let mut end = start;
        for child in self.inside(index) {
            match self.name(child) {
                Name::DefinitionTerm => {
                    start = self.lead(child);
                    end = self.end(child);
                    term = self.content(child);
                }
                Name::BlankLineEnding if bodies.is_empty() => compact = false,
                Name::DefinitionBody => {
                    // A body ends with its last line, the whitespace after
                    // its marker included; a whitespace-only line after it
                    // is not its own.
                    let content = self.block_content(child);
                    // Its last block's end: a block in it, as a nested
                    // list, may hold the line ending after its last line.
                    let last = content.last().map_or_else(|| self.last(child).1, Node::end);
                    let inside = self.inside(child);
                    let marker = inside
                        .iter()
                        .position(|token| self.name(*token) == Name::DefinitionBodyPrefix);
                    let lead = marker
                        .and_then(|at| inside.get(at + 1))
                        .filter(|space| self.name(**space) == Name::SpaceOrTab)
                        .map_or(last, |space| self.end(*space));
                    end = end.max(last).max(lead);
                    bodies.push(content);
                }
                _ => {}
            }
        }
        Node::new(
            Kind::Definition {
                term,
                bodies,
                compact,
            },
            Self::whole(start, end),
        )
    }

    fn list_item(&mut self, index: usize) -> Node {
        let (last, content_end) = self.last(index);
        // An item with no content is closed by the blank line after it,
        // unless that line is indented to its content: the item goes on to
        // the end of the line's whitespace.
        let end = if self.name(last) == Name::ListItemPrefix {
            self.void_tail(index)
                .unwrap_or_else(|| line_stop(self.bytes, content_end))
        } else {
            self.blank_tail(last).unwrap_or(content_end)
        };
        let runs = Self::whole(self.lead(index), end);
        let status = self.status(index);
        if let Some(first) = self.item_first(index) {
            self.item_paragraph = Some(first);
        }
        // The anchor of an item around this one, which its first paragraph
        // named before this item started, is that item's.
        let held = self.item_anchor.take();
        let content = self.block_content(index);
        let mut node = Node::new(Kind::ListItem { status, content }, runs);
        node.anchor = self
            .item_anchor
            .take()
            .or_else(|| self.named.remove(&index));
        self.item_anchor = held;
        node
    }

    /// The first block of the list item at `index` when the block identifier
    /// on the item's first line, in that block, names the item.
    fn item_first(&self, index: usize) -> Option<usize> {
        self.child(index, Name::ListItemPrefix)?;
        let first = self
            .inside(index)
            .into_iter()
            .find(|child| !between(self.name(*child)) && self.name(*child) != Name::ListItemPrefix);
        if let Some(first) = first {
            let line = self.events[index].point.line;
            let named = matches!(
                self.name(first),
                Name::Paragraph | Name::BlockIdentifierLine
            ) && self
                .child(first, Name::BlockIdentifier)
                .is_some_and(|identifier| self.events[identifier].point.line == line);
            if named {
                return Some(first);
            }
        }
        None
    }

    /// Where the whitespace-only lines after the empty list item at `index`
    /// end, when the first is indented to its content: an empty item goes
    /// on over them, as over a line indented to an item's content, and then
    /// over empty lines too.
    fn void_tail(&self, index: usize) -> Option<usize> {
        let marker = self
            .child(index, Name::ListItemPrefix)
            .and_then(|prefix| self.child(prefix, Name::ListItemMarker))?;
        // The indent of the item's content past the prefixes of the
        // containers around it, which a line's own prefixes may make wider
        // or narrower than on the item's line.
        let size =
            self.events[self.exits[marker]].point.column + 1 - self.events[index].point.column;
        let mut at = self.exits[index] + 1;
        let mut found = None;
        let mut ended = false;
        while at < self.events.len() {
            let event = &self.events[at];
            if event.kind == EventKind::Exit {
                // A blank line ends a block quote: it is not inside it.
                if event.name == Name::BlockQuote {
                    break;
                }
                at += 1;
                continue;
            }
            match event.name {
                Name::BlankLineEnding | Name::LineEnding if !ended => {
                    ended = true;
                }
                // An empty line goes on with an item that went on.
                Name::BlankLineEnding if found.is_some() => {
                    found = Some(event.point.index);
                }
                // The whitespace before a container's marker is not the
                // line's own.
                Name::SpaceOrTab if line_stop(self.bytes, self.end(at)) != self.end(at) => {}
                Name::SpaceOrTab if ended => {
                    if self.events[self.exits[at]].point.column - event.point.column < size {
                        break;
                    }
                    found = Some(self.end(at));
                    ended = false;
                }
                name if prefix(name) => {}
                _ => break,
            }
            at = self.exits[at] + 1;
        }
        found
    }

    /// The task status of the list item at `index`: the value of the check
    /// that ends its prefix.
    fn status(&self, index: usize) -> Option<Status> {
        let prefix = self.child(index, Name::ListItemPrefix)?;
        let check = self.child(prefix, Name::TaskListItemCheck)?;
        let value = self.child(check, Name::TaskListItemValue)?;
        match self.bytes[self.start(value)] {
            b' ' => Some(Status::Open),
            b'x' | b'X' => Some(Status::Done),
            b'?' => Some(Status::Question),
            _ => Some(Status::Cancelled),
        }
    }

    fn reference(&self, index: usize) -> Node {
        let label = self
            .child(index, Name::DefinitionLabel)
            .and_then(|label| self.child(label, Name::DefinitionLabelText))
            .map(|string| self.label(string))
            .unwrap_or_default();
        let dest = self
            .child(index, Name::DefinitionDestination)
            .map(|dest| self.dest(dest))
            .unwrap_or_default();
        let title = self.child(index, Name::DefinitionTitle).map(|title| {
            self.child(title, Name::DefinitionTitleText)
                .map(|string| self.string(string, self.exits[string] + 1))
                .unwrap_or_default()
        });
        Node::new(
            Kind::Reference {
                label,
                dest: Destination::Url(dest),
                title,
            },
            self.span(self.lead(index), self.end(index)),
        )
    }

    /// The decoded string of a definition or resource destination.
    fn dest(&self, index: usize) -> String {
        if matches!(
            self.name(index),
            Name::DefinitionDestinationText | Name::ResourceDestinationText
        ) {
            return self.string(index, self.exits[index] + 1);
        }
        for child in self.inside(index) {
            if matches!(
                self.name(child),
                Name::DefinitionDestinationLiteral
                    | Name::DefinitionDestinationRaw
                    | Name::DefinitionDestinationText
                    | Name::ResourceDestinationLiteral
                    | Name::ResourceDestinationRaw
                    | Name::ResourceDestinationText
            ) {
                return self.dest(child);
            }
        }
        String::new()
    }

    fn table(&mut self, index: usize) -> Node {
        let columns = table_align(self.events, index);
        let mut head = vec![];
        let mut content = vec![];
        for child in self.inside(index) {
            let into = match self.name(child) {
                Name::TableHead => &mut head,
                Name::TableBody => &mut content,
                _ => continue,
            };
            for row in self.inside(child) {
                if self.name(row) == Name::TableRow {
                    into.push(self.table_row(row, columns.len()));
                }
            }
        }
        Node::new(
            Kind::Table {
                columns,
                head,
                content,
            },
            Self::whole(self.lead(index), self.end(index)),
        )
    }

    fn table_row(&mut self, index: usize, columns: usize) -> Node {
        let (mut cells, _) = self.row_cells(index, (false, columns), false);
        // A absent cell takes the last byte of its row.
        let end = self.end(index);
        let start = end.saturating_sub(1).max(self.start(index));
        while cells.len() < columns {
            cells.push(Node::new(
                Kind::TableCell { content: vec![] },
                Bounds::new(start, end),
            ));
        }
        let span = self.span(self.lead(index), end);
        Node::new(Kind::TableRow { cells }, span)
    }

    /// The cells that the row at `index` has here, of a table of `columns`
    /// columns. In a tile that starts in the row (`before`), cells of it
    /// are in tiles before, and the pipe before the tile opens the first
    /// cell here: each cell here is told, as the tile does not know how
    /// much are before. Else the row has no more cells than its table has
    /// columns.
    /// A tile that ends in the text of a cell (`cut`) has what is here of
    /// that cell as the last one, also when none of its text is: whether
    /// it is one of the cells of the row is told with them.
    fn row_cells(
        &mut self,
        index: usize,
        (before, columns): (bool, usize),
        cut: bool,
    ) -> (Vec<Node>, bool) {
        let mut cells = vec![];
        for child in self.inside(index) {
            if self.name(child) != Name::TableCell {
                continue;
            }
            self.cell = true;
            let content = match self.child(child, Name::TableCellText) {
                Some(text) => self.line_content(text),
                None => vec![],
            };
            self.cell = false;
            // A cell lies between its dividers; one alone closes it after
            // its content, and opens it otherwise. An empty cell takes the
            // divider that closes it.
            let parts = self.inside(child);
            let dividers: Vec<usize> = parts
                .iter()
                .copied()
                .filter(|part| self.name(*part) == Name::TableCellDivider)
                .collect();
            let mut start = self.start(child);
            let mut end = self.end(child);
            match dividers[..] {
                // The pipe before the tile opens the cell.
                [close, ..] if before && cells.is_empty() => end = self.start(close),
                [] if before && cells.is_empty() => {}
                [open, close, ..] => {
                    start = self.end(open);
                    end = self.start(close);
                }
                [one]
                    if parts
                        .iter()
                        .take_while(|part| **part != one)
                        .any(|part| self.name(*part) != Name::SpaceOrTab) =>
                {
                    end = self.start(one);
                }
                [one] => start = self.end(one),
                [] => {}
            }
            // A cell no divider opens starts after the whitespace before it.
            if start == self.start(child) && !(before && cells.is_empty()) {
                if let Some(&first) = parts.first() {
                    if self.name(first) == Name::SpaceOrTab && end > self.end(first) {
                        start = self.end(first);
                    }
                }
            }
            if start == end && end < self.end(index) {
                end += 1;
            }
            cells.push(Node::new(
                Kind::TableCell { content },
                self.span(start, end),
            ));
        }
        let left = if before { usize::MAX } else { columns };
        // The cell that the tile ends in starts after the pipe that
        // closes the last one here.
        let end = self.end(index);
        if cut && cells.last().is_none_or(|cell| cell.span.end < end) {
            cells.push(Node::new(
                Kind::TableCell { content: vec![] },
                Bounds::new(end, end),
            ));
        }
        let kept = cells.len() <= left;
        cells.truncate(left);
        (cells, cut && kept)
    }

    // Strings.

    /// The decoded value of the string content in events `from..to`. The
    /// whitespace that starts a line is the block's, not the string's, and
    /// every line ending is a line feed, as in a literal.
    fn string(&self, from: usize, to: usize) -> String {
        let mut value = String::new();
        let mut index = from;
        let mut line_start = false;
        while index < to {
            if self.events[index].kind == EventKind::Enter {
                let name = self.name(index);
                let at_line_start = line_start;
                line_start = name == Name::LineEnding
                    || (at_line_start && (prefix(name) || name == Name::SpaceOrTab));
                match name {
                    _ if at_line_start && (prefix(name) || name == Name::SpaceOrTab) => {
                        index = self.exits[index];
                    }
                    Name::Data | Name::SpaceOrTab => {
                        value.push_str(self.text(index));
                        index = self.exits[index];
                    }
                    Name::LineEnding => {
                        value.push('\n');
                        index = self.exits[index];
                    }
                    Name::CharacterEscape => {
                        value.push_str(&self.text(index)[1..]);
                        index = self.exits[index];
                    }
                    Name::CharacterReference => {
                        value.push_str(&self.character_reference(index));
                        index = self.exits[index];
                    }
                    _ => {}
                }
            }
            index += 1;
        }
        value
    }

    /// The decoded value of a character reference.
    fn character_reference(&self, index: usize) -> String {
        let mut marker = b'&';
        let mut value = "";
        for child in self.inside(index) {
            match self.name(child) {
                Name::CharacterReferenceMarkerNumeric => marker = b'#',
                Name::CharacterReferenceMarkerHexadecimal => marker = b'x',
                Name::CharacterReferenceValue => value = self.text(child),
                _ => {}
            }
        }
        decode_character_reference(value, marker).unwrap_or_else(|| self.text(index).into())
    }

    // Inlines.

    /// The inline content of the block content token at `index`.
    fn content(&mut self, index: usize) -> Vec<Node> {
        self.content_range(index + 1, self.exits[index], true)
    }

    /// The inline content of the text at `index`, which is of one line.
    /// Text that a tile was cut in keeps the whitespace at its end, which
    /// the text after it goes on from.
    fn line_content(&mut self, index: usize) -> Vec<Node> {
        let whole = !(self.cut_line && self.end(index) == self.bytes.len());
        self.content_range(index + 1, self.exits[index], whole)
    }

    /// The inline content of the inline token at `index`: a label or a
    /// part, which keeps the whitespace at its end.
    fn label_content(&mut self, index: usize) -> Vec<Node> {
        self.content_range(index + 1, self.exits[index], false)
    }

    fn content_range(&mut self, from: usize, to: usize, trim: bool) -> Vec<Node> {
        let mut nodes = vec![];
        let mut draft: Option<Draft> = None;
        let mut hard = false;
        let mut line_start = true;
        let mut skip_ending = false;
        for index in self.children(from, to) {
            let name = self.name(index);
            let at_line_start = line_start;
            // The prefixes of the containers around a line, and the
            // whitespace around them, go before it.
            line_start = at_line_start
                && (matches!(name, Name::ContainerIndent | Name::BlockQuotePrefix)
                    || name.role() == Role::Space(Space::Whitespace));
            match name.role() {
                Role::Space(Space::Whitespace) if at_line_start => {}
                Role::Inline(Inline::Data) | Role::Space(Space::Whitespace) => {
                    let literal = self.value(index);
                    push_text(
                        &mut draft,
                        self.start(index),
                        self.end(index),
                        &literal,
                        true,
                    );
                }
                Role::Inline(Inline::CharacterEscape) => {
                    // In a cell, `\|` is a pipe before escapes are read, so
                    // an escaped backslash before a pipe is that pipe's
                    // escape.
                    let pipe = self.cell
                        && self.text(index) == "\\\\"
                        && self.bytes.get(self.end(index)) == Some(&b'|');
                    let literal = if pipe {
                        String::new()
                    } else {
                        self.text(index)[1..].to_string()
                    };
                    push_text(
                        &mut draft,
                        self.start(index),
                        self.end(index),
                        &literal,
                        false,
                    );
                }
                Role::Inline(Inline::CharacterReference) => {
                    let literal = self.character_reference(index);
                    push_text(
                        &mut draft,
                        self.start(index),
                        self.end(index),
                        &literal,
                        false,
                    );
                }
                Role::Inline(Inline::HardBreakTail) => {
                    push_text(&mut draft, self.start(index), self.end(index), "", true);
                    hard = true;
                }
                Role::Space(Space::LineEnding) => {
                    line_start = true;
                    if skip_ending {
                        skip_ending = false;
                        continue;
                    }
                    if let Some(text) = &mut draft {
                        let trimmed = text.literal.len() - text.tail;
                        text.literal.truncate(trimmed);
                    }
                    self.flush(&mut nodes, &mut draft);
                    let kind = if hard {
                        Kind::LineBreak
                    } else {
                        Kind::SoftBreak
                    };
                    hard = false;
                    nodes.push(Node::new(
                        kind,
                        self.span(self.start(index), self.end(index)),
                    ));
                }
                Role::Inline(Inline::HardBreakEscape) => {
                    self.flush(&mut nodes, &mut draft);
                    // The break covers the backslash and the line ending.
                    let end = line_end(self.bytes, self.end(index));
                    nodes.push(Node::new(
                        Kind::LineBreak,
                        self.span(self.start(index), end),
                    ));
                    skip_ending = true;
                }
                Role::Inline(Inline::Custom) => {
                    let s_idx = self.start(index);
                    let e_idx = self.end(index);
                    if let Some((_, _, lit, as_code)) = self
                        .custom_tokens
                        .iter()
                        .find(|(cs, ce, _, _)| *cs == s_idx && *ce == e_idx)
                    {
                        if *as_code {
                            self.flush(&mut nodes, &mut draft);
                            nodes.push(Node::new(
                                Kind::Code {
                                    literal: lit.clone(),
                                },
                                self.span(s_idx, e_idx),
                            ));
                        } else {
                            push_text(&mut draft, s_idx, e_idx, lit, false);
                        }
                    }
                }
                Role::Inline(_)
                | Role::Space(Space::BlankLineEnding)
                | Role::Part
                | Role::Block(_) => {
                    self.flush(&mut nodes, &mut draft);
                    if let Some(node) = self.inline(index) {
                        nodes.push(node);
                    }
                }
            }
        }
        // Whitespace at the end of block content is not content.
        if trim {
            if let Some(text) = &mut draft {
                let cut = text.tail;
                text.literal.truncate(text.literal.len() - cut);
                text.end -= cut.min(text.end - text.start);
            }
        }
        self.flush(&mut nodes, &mut draft);
        nodes
    }

    fn flush(&self, nodes: &mut Vec<Node>, draft: &mut Option<Draft>) {
        if let Some(text) = draft.take() {
            if !text.literal.is_empty() {
                nodes.push(Node::new(
                    Kind::Text {
                        literal: text.literal,
                    },
                    self.span(text.start, text.end),
                ));
            }
        }
    }

    /// The inline at `index`: the node built for it.
    fn inline(&mut self, index: usize) -> Option<Node> {
        match self.built.remove(&index) {
            Some(node) => Some(node),
            None => self.inline_node(index),
        }
    }

    fn inline_node(&mut self, index: usize) -> Option<Node> {
        let name = self.name(index);
        let runs = self.span(self.start(index), self.end(index));
        let inline = match name.role() {
            Role::Inline(inline) => inline,
            Role::Block(_) | Role::Space(_) | Role::Part => return None,
        };
        let kind = match inline {
            Inline::Emphasis => Kind::Emphasis {
                content: self.part_content(index, Name::EmphasisText),
            },
            Inline::Strong => Kind::Strong {
                content: self.part_content(index, Name::StrongText),
            },
            Inline::Strikethrough => Kind::Strikethrough {
                content: self.part_content(index, Name::StrikethroughText),
            },
            Inline::Insertion => Kind::Insertion {
                content: self.part_content(index, Name::InsertionText),
            },
            Inline::Mark => Kind::Mark {
                content: self.part_content(index, Name::MarkText),
            },
            Inline::Subscript => Kind::Subscript {
                content: self.script_content(index, Name::SubscriptText),
            },
            Inline::Superscript => Kind::Superscript {
                content: self.script_content(index, Name::SuperscriptText),
            },
            Inline::CodeText => Kind::Code {
                literal: self.code(index, Name::CodeTextData),
            },
            Inline::Formula => self.formula(index),
            Inline::HtmlText => {
                // Its sequences are apart where it is a comment, and none
                // of what a comment holds: HTML holds them. One that goes
                // on from the piece before has none here.
                let lead = self.share(index).0 == Some(LexMode::HtmlComment);
                let sequenced = lead || self.child(index, Name::HtmlCommentSequence).is_some();
                if sequenced && self.has_comments {
                    Kind::Comment {
                        literal: self.merged_literal(index, &[Name::HtmlTextData]),
                    }
                } else {
                    Kind::Html {
                        literal: self.merged_literal(
                            index,
                            &[Name::HtmlTextData, Name::HtmlCommentSequence],
                        ),
                    }
                }
            }
            Inline::Comment => {
                let literal = self.merged_literal(index, &[Name::CommentText]);
                Kind::Comment {
                    // In a table cell, an escaped pipe is the cell's.
                    literal: self.unpiped(&literal),
                }
            }
            Inline::Autolink => {
                let mut dest = String::new();
                let mut text = None;
                for child in self.inside(index) {
                    match self.name(child) {
                        // Character references are read in an autolink
                        // (CommonMark 2.5); backslash escapes are not.
                        Name::AutolinkProtocol => {
                            dest = references(self.text(child));
                            text = Some(child);
                        }
                        Name::AutolinkEmail => {
                            dest = format!("mailto:{}", references(self.text(child)));
                            text = Some(child);
                        }
                        _ => {}
                    }
                }
                let content = text
                    .map(|child| {
                        Node::new(
                            Kind::Text {
                                literal: references(self.text(child)),
                            },
                            self.span(self.start(child), self.end(child)),
                        )
                    })
                    .into_iter()
                    .collect();
                Kind::Link {
                    dest: Destination::Url(dest),
                    title: None,
                    content,
                }
            }
            Inline::Literal => {
                // An address read across escapes holds their pieces.
                let literal = if self.exits[index] > index + 1 {
                    self.string(index + 1, self.exits[index])
                } else {
                    self.unpiped(self.text(index))
                };
                let dest = match name {
                    Name::AutolinkLiteralWww => format!("http://{literal}"),
                    Name::AutolinkLiteralEmail => format!("mailto:{literal}"),
                    _ => literal.clone(),
                };
                Kind::Link {
                    dest: Destination::Url(dest),
                    title: None,
                    content: vec![Node::new(Kind::Text { literal }, runs)],
                }
            }
            Inline::Media => self.link(index),
            Inline::CrossLink => self.cross_link(index),
            Inline::Directive => self.directive(index),
            Inline::Span => Kind::Span {
                content: match self
                    .child(index, Name::Label)
                    .and_then(|label| self.child(label, Name::LabelText))
                {
                    Some(text) => self.label_content(text),
                    None => vec![],
                },
            },
            Inline::CitationKey => Kind::Cite {
                citations: vec![self.citation(index, Mode::AuthorInText)],
            },
            Inline::Cite => {
                // A key with a tail: its citation starts the cite, at the key.
                let mut mode = Mode::AuthorInText;
                let mut citations = vec![];
                for child in self.inside(index) {
                    match self.name(child) {
                        Name::Citation => {
                            citations.push(self.citation(child, mode));
                            mode = Mode::Normal;
                        }
                        _ => mode = Mode::Normal,
                    }
                }
                Kind::Cite { citations }
            }
            Inline::Topic => Kind::Topic {
                name: self
                    .child(index, Name::TopicText)
                    .map(|name| self.text(name).to_string())
                    .unwrap_or_default(),
            },
            Inline::FootnoteCall => {
                let label = self
                    .child(index, Name::Label)
                    .and_then(|label| self.child(label, Name::LabelText))
                    .map(|text| self.label(text))
                    .unwrap_or_default();
                let citation = Node::new(
                    Kind::Citation {
                        referent: Referent::Footnote(Note::Label(label)),
                        prefix: vec![],
                        suffix: vec![],
                    },
                    // A call that starts before the text has its `]` here.
                    self.span(
                        (self.start(index) + 1).min(self.end(index) - 1),
                        self.end(index) - 1,
                    ),
                );
                Kind::Cite {
                    citations: vec![citation],
                }
            }
            Inline::Note => {
                let text = self
                    .child(index, Name::Label)
                    .and_then(|label| self.child(label, Name::LabelText));
                let (content, inner) = match text {
                    Some(text) => {
                        let end = note_end(
                            |at| self.bytes.get(at).copied(),
                            self.start(text),
                            self.end(text),
                        );
                        (self.label_content(text), self.span(self.start(text), end))
                    }
                    None => (vec![], runs),
                };
                let note = Node::new(
                    Kind::Footnote {
                        label: None,
                        content,
                    },
                    runs,
                );
                let citation = Node::new(
                    Kind::Citation {
                        referent: Referent::Footnote(Note::Inline(Box::new(note))),
                        prefix: vec![],
                        suffix: vec![],
                    },
                    inner,
                );
                Kind::Cite {
                    citations: vec![citation],
                }
            }
            // Text and custom tokens, compiled by `content_range`.
            Inline::Data
            | Inline::CharacterEscape
            | Inline::CharacterReference
            | Inline::HardBreakTail
            | Inline::HardBreakEscape
            | Inline::Custom => return None,
        };
        let mut node = Node::new(kind, runs);
        if let Some(attributes) = self.child(index, Name::Attributes) {
            self.attributes(attributes, &mut node);
        }
        Some(node)
    }

    /// Give `node` the anchor, classes, and records of the attributes at
    /// `index`, in source order; a later anchor replaces an earlier one, and
    /// an empty one is none.
    fn attributes(&self, index: usize, node: &mut Node) {
        for member in self.inside(index) {
            match self.name(member) {
                Name::AttributeId => node.anchor = Some(self.text(member)[1..].to_string()),
                Name::AttributeClass => {
                    node.attributes
                        .classes
                        .push(self.text(member)[1..].to_string());
                }
                Name::AttributeRecord => {
                    let name = self
                        .child(member, Name::AttributeNameText)
                        .map_or("", |name| self.text(name));
                    // A bare name is `true`; an empty value has no token.
                    let value = match self.child(member, Name::AttributeValue) {
                        Some(value) => self.attribute_value(value),
                        None if self.child(member, Name::AttributeEquals).is_some() => {
                            String::new()
                        }
                        None => "true".to_string(),
                    };
                    match name {
                        "id" => node.anchor = Some(value),
                        "class" => node.attributes.classes.extend(
                            value
                                .split([' ', '\t', '\n', '\u{c}', '\r'])
                                .filter(|class| !class.is_empty())
                                .map(ToString::to_string),
                        ),
                        _ => node.attributes.records.push(Record {
                            name: name.to_string(),
                            value,
                        }),
                    }
                }
                _ => {}
            }
        }
        if node.anchor.as_deref() == Some("") {
            node.anchor = None;
        }
    }

    /// The decoded attribute value at `index`: a quoted one decodes escapes
    /// and character references, and reads a line ending as a space; an
    /// unquoted one decodes escapes.
    fn attribute_value(&self, index: usize) -> String {
        let quoted = self.child(index, Name::AttributeValueMarker).is_some();
        let mut value = String::new();
        for part in self.inside(index) {
            match self.name(part) {
                Name::LineEnding => value.push(' '),
                Name::AttributeValueText => {
                    value.push_str(&unescape(self.text(part), quoted));
                }
                _ => {}
            }
        }
        value
    }

    /// The `data` and line endings inside the token at `index`, in order.
    fn merged_literal(&self, index: usize, data: &[Name]) -> String {
        let mut literal = String::new();
        for child in self.inside(index) {
            let name = self.name(child);
            if data.contains(&name) {
                literal.push_str(&self.value(child));
            } else if name == Name::LineEnding {
                // A literal's line ends are line feeds, as in a block's.
                literal.push(RAW_BREAK);
            }
        }
        literal
    }

    /// The inline content of the part `name` of the token at `index`.
    /// The citation at `index`: a citation token, or a bare key, which is
    /// one of `mode` unless its marker suppresses the author.
    fn citation(&mut self, index: usize, mode: Mode) -> Node {
        let key = if self.name(index) == Name::CitationKey {
            Some(index)
        } else {
            self.child(index, Name::CitationKey)
        };
        let mut name = String::new();
        let mut mode = mode;
        if let Some(key) = key {
            for child in self.inside(key) {
                match self.name(child) {
                    Name::CitationMarker if self.text(child).starts_with('-') => {
                        mode = Mode::SuppressAuthor;
                    }
                    Name::CitationKeyText => name = self.text(child).to_string(),
                    _ => {}
                }
            }
        }
        // The suffix is the last such part: one that goes on from the
        // text before and holds nothing here is before where it starts.
        let after = self
            .inside(index)
            .into_iter()
            .rev()
            .find(|child| self.name(*child) == Name::CitationSuffix);
        let (prefix, suffix) = if key == Some(index) {
            (vec![], vec![])
        } else {
            (
                self.part_content(index, Name::CitationPrefix),
                after.map_or(vec![], |part| self.label_content(part)),
            )
        };
        // A citation is where what it holds is: it starts with the first
        // of that, which is after the whitespace that a line starts with,
        // and one that goes on in the text after this one ends where the
        // text does, past what it holds so far.
        let end = after
            .or_else(|| self.child(index, Name::CitationKey))
            .or_else(|| self.child(index, Name::CitationPrefix))
            .map_or(self.start(index), |part| self.end(part));
        let end = if key == Some(index) {
            self.end(index)
        } else {
            end
        };
        let mut span = self.span(self.start(index), end);
        let marker = key
            .and_then(|key| self.inside(key).into_iter().next())
            .map(|child| self.span(self.start(child), end).start);
        let held = [prefix.first().map(|node| node.span.start), marker]
            .into_iter()
            .flatten()
            .next()
            .or_else(|| suffix.first().map(|node| node.span.start));
        if let Some(start) = held {
            span.start = start.min(span.end);
        }
        Node::new(
            Kind::Citation {
                referent: Referent::Bib { key: name, mode },
                prefix,
                suffix,
            },
            span,
        )
    }

    /// The content of a superscript or subscript, where an escaped space is a
    /// non-breaking space.
    fn script_content(&mut self, index: usize, name: Name) -> Vec<Node> {
        let mut content = self.part_content(index, name);
        script_text(&mut content);
        content
    }

    fn part_content(&mut self, index: usize, name: Name) -> Vec<Node> {
        match self.child(index, name) {
            Some(part) => self.label_content(part),
            None => vec![],
        }
    }

    /// Whether the raw text at `index` goes on from before the input, as
    /// what, and whether it goes on after the input.
    fn share(&self, index: usize) -> (Option<LexMode>, bool) {
        let at = self.start(index);
        let lead = self.shares.0.filter(|(start, _)| *start == at);
        (lead.map(|(_, mode)| mode), self.shares.1 == Some(at))
    }

    /// An inline formula. Of one that goes on from the piece before or
    /// in the piece after, the literal is what is here of its body, which
    /// is whole once each part is of it ([`formula_whole`]).
    fn formula(&self, index: usize) -> Kind {
        let (lead, tail) = self.share(index);
        let mut opener = "";
        let mut body = String::new();
        for child in self.inside(index) {
            match self.name(child) {
                Name::FormulaSequence if opener.is_empty() && body.is_empty() => {
                    opener = self.text(child);
                }
                Name::FormulaText => body.push_str(&self.unpiped(self.text(child))),
                Name::LineEnding => body.push(RAW_BREAK),
                _ => {}
            }
        }
        let form = match (lead, opener) {
            (Some(LexMode::Formula { form }), _) => form,
            (_, "$$") => Form::Dollars,
            (_, "\\\\(") => Form::Round,
            (_, "\\\\[") => Form::Square,
            _ => Form::Dollar,
        };
        let whole = lead.is_none() && !tail;
        body = formula_body(form, body, whole);
        if whole {
            formula_whole(&mut body);
        }
        Kind::Formula {
            mode: if matches!(form, Form::Dollars | Form::Square) {
                Placement::Standalone
            } else {
                Placement::Embedded
            },
            literal: body,
        }
    }

    /// The literal of a code span. Of one that goes on from the piece
    /// before or in the piece after, it is what is here of the literal,
    /// which is whole once each part is of it ([`code_whole`]).
    fn code(&self, index: usize, data: Name) -> String {
        let (lead, tail) = self.share(index);
        let mut literal = String::new();
        // The spaces and tabs that start a line, after its container
        // prefixes, are the paragraph's, which strips them (CommonMark 4.8),
        // not the code's: they are no data of it.
        for child in self.inside(index) {
            let name = self.name(child);
            if name == data {
                literal.push_str(&self.unpiped(self.text(child)));
            } else if name == Name::LineEnding {
                literal.push(CODE_BREAK);
            }
        }
        if lead.is_none() && !tail {
            code_whole(&mut literal);
        }
        literal
    }

    /// The value of literal `text`: in a table cell, an escaped pipe is the
    /// cell's, so it is a pipe.
    fn unpiped(&self, text: &str) -> String {
        unpiped(text, self.cell)
    }

    /// A directive in text: its name, and its label from bracket to bracket.
    fn directive(&mut self, index: usize) -> Kind {
        let name = self
            .child(index, Name::DirectiveNameText)
            .map(|name| self.unpiped(self.text(name)))
            .unwrap_or_default();
        let label = self.directive_label(index);
        Kind::Directive { name, label }
    }

    /// The name and the label of the directive (leaf) at `index`, or of the
    /// opening fence of a directive (container).
    fn directive_head(&mut self, index: usize) -> (String, Option<Box<Node>>) {
        let name = self
            .child(index, Name::DirectiveNameText)
            .map(|name| self.unpiped(self.text(name)))
            .unwrap_or_default();
        (name, self.directive_label(index))
    }

    /// The label of the directive at `index`, from bracket to bracket.
    fn directive_label(&mut self, index: usize) -> Option<Box<Node>> {
        self.child(index, Name::DirectiveLabel).map(|label| {
            let runs = self.span(self.start(label), self.end(label));
            Box::new(Node::new(
                Kind::DirectiveLabel {
                    content: self.label_content(label),
                },
                runs,
            ))
        })
    }

    /// A cross link or a cross embed.
    fn cross_link(&self, index: usize) -> Kind {
        let mut embed = false;
        let mut written = String::new();
        let mut label: Option<String> = None;
        for child in self.inside(index) {
            match self.name(child) {
                Name::CrossLinkMarker if self.text(child).starts_with('!') => embed = true,
                Name::CrossLinkDest => written.push_str(self.text(child)),
                Name::CrossLinkSeparator => label = Some(String::new()),
                Name::CrossLinkLabel => {
                    let text = self.text(child);
                    let found = label.get_or_insert_with(String::new);
                    // In a cell, an escaped pipe is a pipe of the label.
                    if embed {
                        found.push_str(text);
                    } else {
                        found.push_str(&self.unpiped(text));
                    }
                }
                _ => {}
            }
        }
        let dest = match written.find('#') {
            Some(hash) => {
                let anchor = &written[hash + 1..];
                // A block identifier: `^` and one part of letters, digits,
                // and dashes.
                let id = anchor.strip_prefix('^').filter(|id| {
                    !id.is_empty()
                        && id
                            .bytes()
                            .all(|code| code.is_ascii_alphanumeric() || code == b'-')
                });
                Destination::Cross {
                    path: written[..hash].to_string(),
                    anchor: Some(id.unwrap_or(anchor).to_string()),
                }
            }
            None => Destination::Cross {
                path: written,
                anchor: None,
            },
        };
        if !embed {
            return Kind::CrossLink { dest, label };
        }
        let mut dimensions = None;
        if let Some(text) = &label {
            if let Some((rest, _, found)) = label_dimensions(text, Pipes::Cross) {
                dimensions = Some(found);
                label = Some(rest.to_string());
            }
        }
        Kind::CrossEmbed {
            dest,
            label,
            dimensions,
        }
    }

    /// A link or an image.
    fn link(&mut self, index: usize) -> Kind {
        let label = self.child(index, Name::Label);
        let text = label.and_then(|label| self.child(label, Name::LabelText));
        let mut content = match text {
            Some(text) => self.label_content(text),
            None => vec![],
        };
        // The label ends where its `]` is: one that goes on in the text
        // of another piece ends there, and one that goes on from the
        // text of another piece is more than what is here of it.
        let ends = |name: Name| label.is_some_and(|label| self.child(label, name).is_some());
        let dimensions = match text {
            Some(text) if self.name(index) == Name::Image && ends(Name::LabelEnd) => {
                let whole = ends(Name::LabelImage);
                self.label_dimensions(text, whole, &mut content)
            }
            _ => None,
        };
        let mut dest = Destination::Url(String::new());
        let mut title = None;
        if let Some(resource) = self.child(index, Name::Resource) {
            if let Some(found) = self.child(resource, Name::ResourceDestination) {
                dest = Destination::Url(self.dest(found));
            }
            if let Some(found) = self.child(resource, Name::ResourceTitle) {
                title = Some(
                    self.child(found, Name::ResourceTitleText)
                        .map(|string| self.string(string, self.exits[string] + 1))
                        .unwrap_or_default(),
                );
            }
        } else {
            let reference = self
                .child(index, Name::Reference)
                .and_then(|reference| self.child(reference, Name::ReferenceText));
            dest = Destination::Reference(match (reference, text) {
                (Some(string), _) => self.label(string),
                (None, Some(text)) => self.label(text),
                (None, None) => String::new(),
            });
        }
        if self.name(index) == Name::Link {
            Kind::Link {
                dest,
                title,
                content,
            }
        } else {
            Kind::Embed {
                dest,
                title,
                dimensions,
                content,
            }
        }
    }

    /// The dimensions at the end of the image label text at `index`, which
    /// `content` is compiled from, taken out of its last text: after its
    /// last separator, or as all of the label: `whole` tells that the
    /// text is all of the label, and not what a piece holds of one that
    /// starts in the text before it.
    fn label_dimensions(
        &self,
        index: usize,
        whole: bool,
        content: &mut Vec<Node>,
    ) -> Option<Dimensions> {
        let (start, end) = (self.start(index), self.end(index));
        let pipes = if self.cell { Pipes::Cell } else { Pipes::Image };
        let (rest, width, dimensions) = label_dimensions(self.text(index), pipes)?;
        // A text that goes on from the text of a piece before starts at a
        // word: whitespace is before it, which no dimensions come after.
        if rest.is_empty() && !whole {
            return None;
        }
        let cut = start + rest.len();
        if rest.is_empty() && content.len() > 1 {
            return None;
        }
        let last = content.last_mut()?;
        let (from, to) = (last.start(), last.end());
        let literal = match &mut last.kind {
            Kind::Text { literal } if from <= cut && to == end => literal,
            _ => return None,
        };
        // The separator, if any, is one byte of the literal, and each digit
        // one.
        let size = end - cut - width.saturating_sub(1);
        if size >= literal.len() {
            content.pop();
        } else {
            literal.truncate(literal.len() - size);
            last.span.end = cut;
        }
        Some(dimensions)
    }
}

/// `text` with each character reference decoded.
fn references(text: &str) -> String {
    let mut result = String::new();
    let mut from = 0;
    let mut index = 0;
    while let Some(at) = text[index..].find('&') {
        index += at;
        match decode_at(text, index) {
            Some((value, end)) => {
                result.push_str(&text[from..index]);
                result.push_str(&value);
                from = end;
                index = end;
            }
            None => index += 1,
        }
    }
    result.push_str(&text[from..]);
    result
}

/// `text` with each backslash before ASCII punctuation dropped, and, when
/// `references`, each character reference decoded.
fn unescape(text: &str, references: bool) -> String {
    let bytes = text.as_bytes();
    let mut result = String::new();
    let mut from = 0;
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'\\' && bytes.get(index + 1).is_some_and(u8::is_ascii_punctuation) {
            result.push_str(&text[from..index]);
            from = index + 1;
            index += 2;
        } else if bytes[index] == b'&' && references {
            if let Some((value, end)) = decode_at(text, index) {
                result.push_str(&text[from..index]);
                result.push_str(&value);
                from = end;
                index = end;
            } else {
                index += 1;
            }
        } else {
            index += 1;
        }
    }
    result.push_str(&text[from..]);
    result
}

/// How a label's pipes separate dimensions.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Pipes {
    /// A cross embed's: `|` or `\|`.
    Cross,
    /// An image's: `|`, and a backslash escapes the byte after it.
    Image,
    /// An image's in a table cell, where each `\|` is a `|` first.
    Cell,
}

/// The dimensions at the end of the embed label `label`, after its last
/// separator or as all of it, the label before them, and the width of the
/// separator.
fn label_dimensions(label: &str, pipes: Pipes) -> Option<(&str, usize, Dimensions)> {
    let source = label.as_bytes();
    // The dimensions are digits and `x`, so the last separator, if any, is
    // right before the bytes of those at the end: read back from there, so a
    // long label costs no more than a short one.
    let mut tail = source.len();
    while tail > 0 && matches!(source[tail - 1], b'0'..=b'9' | b'x') {
        tail -= 1;
    }
    let cut = if tail == 0 {
        None
    } else if source[tail - 1] == b'|' {
        let pipe = tail - 1;
        // The backslashes right before the pipe.
        let mut first = pipe;
        while first > 0 && source[first - 1] == b'\\' {
            first -= 1;
        }
        let slashes = pipe - first;
        // An image's backslash escapes the byte after it; a cross embed's
        // escapes nothing, and its `\|` is a separator; in a cell each `\|`
        // is a `|` first, and a backslash escapes the byte after it: `\\` is
        // one, and an escaped `\` takes the `|`.
        let escaped = match pipes {
            Pipes::Image => slashes % 2 == 1,
            Pipes::Cell => slashes > 0 && slashes.is_multiple_of(2),
            Pipes::Cross => false,
        };
        if escaped {
            return None;
        }
        let contracted = pipes != Pipes::Image && slashes > 0;
        Some((if contracted { pipe - 1 } else { pipe }, tail))
    } else {
        return None;
    };
    let (rest, tail) = match cut {
        Some((before, after)) => (&label[..before], &label[after..]),
        None => ("", label),
    };
    let width = cut.map_or(0, |(before, after)| after - before);
    if rest.ends_with(whitespace) {
        return None;
    }
    let (across, height) = match tail.split_once('x') {
        Some((across, height)) => (dimension(across)?, Some(dimension(height)?)),
        None => (dimension(tail)?, None),
    };
    Some((
        rest,
        width,
        Dimensions {
            width: across,
            height,
        },
    ))
}

/// A dimension: digits without a leading zero, at most `i32::MAX`.
fn dimension(text: &str) -> Option<u32> {
    if !text.starts_with(|c: char| ('1'..='9').contains(&c))
        || !text.bytes().all(|code| code.is_ascii_digit())
    {
        return None;
    }
    text.parse::<i32>()
        .ok()
        .and_then(|value| u32::try_from(value).ok())
}

/// Add text to the pending text.
fn push_text(draft: &mut Option<Draft>, start: usize, end: usize, literal: &str, written: bool) {
    let blank = literal.len() - literal.trim_end_matches([' ', '\t']).len();
    let text = draft.get_or_insert_with(|| Draft {
        start,
        end,
        literal: String::new(),
        tail: 0,
    });
    text.end = end;
    text.literal.push_str(literal);
    text.tail = if !written {
        0
    } else if blank == literal.len() {
        text.tail + blank
    } else {
        blank
    };
}

/// The end of the line ending at `index`, if one is there.
/// Where the line holding `index` ends, before its line ending.
fn line_stop(bytes: &[u8], mut index: usize) -> usize {
    while index < bytes.len() && !matches!(bytes[index], b'\r' | b'\n') {
        index += 1;
    }
    index
}

fn line_end(bytes: &[u8], index: usize) -> usize {
    match bytes.get(index) {
        Some(b'\r') if bytes.get(index + 1) == Some(&b'\n') => index + 2,
        Some(b'\r' | b'\n') => index + 1,
        _ => index,
    }
}

/// Read the text of `nodes`, which a superscript or a subscript holds: a
/// space after a backslash is a non-breaking space there, in each text it
/// holds but that of a note, which is content of its own. A superscript
/// or subscript holds no other space, so each such pair in a text of it
/// is one.
pub(crate) fn script_text(nodes: &mut [Node]) {
    let mut left: Vec<&mut Node> = nodes.iter_mut().collect();
    while let Some(node) = left.pop() {
        match &mut node.kind {
            Kind::Text { literal } => {
                if literal.contains("\\ ") {
                    *literal = literal.replace("\\ ", "\u{a0}");
                }
            }
            Kind::Footnote { .. } => {}
            _ => left.extend(node.owned_mut()),
        }
    }
}

/// What a line ending is in the literal of code in text, and in that of
/// other raw text.
const CODE_BREAK: char = ' ';
const RAW_BREAK: char = '\n';

/// What is here of the body of a formula of `form`: the backslash forms
/// unescape their closing bracket, and `$`...`$` that is `whole` here,
/// in one piece, loses its backticks. A part of one in more pieces keeps
/// them: a formula that starts with a backtick is read in one piece, and
/// a part whose ends are backticks is no such formula.
fn formula_body(form: Form, body: String, whole: bool) -> String {
    match form {
        Form::Dollar if whole && body.len() > 1 && body.starts_with('`') && body.ends_with('`') => {
            body[1..body.len() - 1].to_string()
        }
        Form::Round => body.replace("\\)", ")"),
        Form::Square => body.replace("\\]", "]"),
        _ => body,
    }
}

/// The value of literal `text`: in a table cell (`cell`), an escaped pipe
/// is the cell's, so it is a pipe.
fn unpiped(text: &str, cell: bool) -> String {
    if cell {
        text.replace("\\|", "|")
    } else {
        text.into()
    }
}

/// The node `shell` of raw text, of what the raw text holds of lines that
/// close none of it and are read as nothing else: `mode` is what the raw
/// text is, and `parts` what it holds as written, with none for each line
/// ending. `cell` tells that the lines are of a table cell.
pub(crate) fn raw_held<'a>(
    shell: &Kind,
    (mode, cell): (LexMode, bool),
    parts: impl Iterator<Item = Option<&'a str>>,
) -> Option<Kind> {
    let code = matches!(shell, Kind::Code { .. });
    // HTML holds an escaped pipe as it is written.
    let cell = cell
        && !matches!(
            mode,
            LexMode::HtmlComment | LexMode::Cdata | LexMode::Instruction
        );
    let mut literal = String::new();
    for part in parts {
        match part {
            Some(text) => literal.push_str(&unpiped(text, cell)),
            None => literal.push(if code { CODE_BREAK } else { RAW_BREAK }),
        }
    }
    match (shell, mode) {
        (Kind::Code { .. }, _) => Some(Kind::Code { literal }),
        (Kind::Comment { .. }, _) => Some(Kind::Comment { literal }),
        (Kind::Html { .. }, _) => Some(Kind::Html { literal }),
        (Kind::Formula { mode, .. }, LexMode::Formula { form }) => Some(Kind::Formula {
            mode: *mode,
            literal: formula_body(form, literal, false),
        }),
        _ => None,
    }
}

/// The literal of a code span, of all that is between its sequences: a
/// space at each end is the sequences', where there is other than spaces.
pub(crate) fn code_whole(literal: &mut String) {
    let bytes = literal.as_bytes();
    if bytes.len() > 2
        && bytes[0] == b' '
        && bytes[bytes.len() - 1] == b' '
        && !bytes.iter().all(|byte| *byte == b' ')
    {
        literal.pop();
        literal.remove(0);
    }
}

/// The literal of a formula, of all that is between its sequences: one
/// space or line ending is off each end, when both ends have one and the
/// body is not all of them.
pub(crate) fn formula_whole(literal: &mut String) {
    let pad = |byte: u8| matches!(byte, b' ' | b'\n' | b'\r');
    let bytes = literal.as_bytes();
    if bytes.len() > 1
        && pad(bytes[0])
        && pad(bytes[bytes.len() - 1])
        && !bytes.iter().all(|byte| pad(*byte))
    {
        literal.pop();
        literal.remove(0);
    }
}

/// The metadata of a properties envelope, of all the lines between its
/// fences.
pub(crate) fn metadata_whole(lines: &str) -> Kind {
    Kind::Metadata {
        fields: Box::new(properties::decode(lines.as_bytes(), 0, lines.len())),
    }
}

/// The literal of HTML that is a comment, of all its lines: what is
/// between its sequences.
pub(crate) fn comment_whole(lines: String) -> String {
    match html_flow::comment(&lines) {
        Some((open, close)) => lines[open.end..close.start].to_string(),
        None => lines,
    }
}

/// Whitespace that a block literal is trimmed of.
const WHITESPACE: &[char] = &[' ', '\t', '\n', '\r'];

/// Inputs to [`compile_tile_items`].
#[derive(Clone, Copy)]
pub(crate) struct TileCompileInput<'a> {
    pub events: &'a [Event],
    pub bytes: &'a [u8],
    pub at_doc_end: bool,
    pub custom_tokens: &'a [(usize, usize, String, bool)],
    /// What each label that starts in the text of a piece before is
    /// looked up as, by where it ends.
    pub labels: &'a [(usize, String)],
    pub profile: Option<&'a crate::session::DialectProfile>,
    pub in_depth: usize,
    pub kept_depth: usize,
    pub entry_flow: FlowState,
    pub exit_flow: FlowState,
    /// Whether the tile ends in a line: in the row that `exit_flow` tells.
    pub entry_mid: bool,
    pub exit_mid: bool,
    pub exit_frames: &'a [ContainerFrame],
    /// Where the raw text starts that goes on from the piece before, and
    /// what it is; and where the raw text starts that goes on in the
    /// piece after.
    pub shares: (Option<(usize, LexMode)>, Option<usize>),
}

enum SpineTask {
    ScopeSlice {
        from: usize,
        to: usize,
    },
    EmitItemStep {
        item_depth: usize,
        from: usize,
        to: usize,
    },
    EmitClose {
        enter: usize,
        kind: Container,
    },
}

fn item_between_token(name: Name) -> bool {
    matches!(
        name,
        Name::LineEnding
            | Name::BlankLineEnding
            | Name::SpaceOrTab
            | Name::ContainerIndent
            | Name::ListItemPrefix
            | Name::BlockQuotePrefix
    )
}

/// How much columns the table has that is open where the tile starts.
fn entry_columns(input: &TileCompileInput<'_>) -> usize {
    columns_of(input.entry_flow)
}

/// How much columns the table has that `flow` is in.
fn columns_of(flow: FlowState) -> usize {
    match flow {
        FlowState::Table { columns } | FlowState::TableRow { columns, .. } => columns,
        _ => 0,
    }
}

/// Compile a tile's expanded event stream into optional `Metadata` and bracketed [`TileItem`]s.
#[allow(clippy::too_many_lines)]
pub(crate) fn compile_tile_items(
    input: TileCompileInput<'_>,
    in_frames: &[ContainerFrame],
) -> Vec<TileItem> {
    let mut compiler = Compiler::new(
        input.events,
        input.bytes,
        input.at_doc_end,
        input.custom_tokens,
        input.profile,
    );
    compiler.labels = input.labels;
    compiler.cut_line = input.exit_mid;
    compiler.shares = input.shares;
    compiler.cut_start = input.entry_mid;
    let d_in = input.in_depth;
    let kept = input.kept_depth;
    let d_out = input.exit_frames.len();

    let mut open_enters = vec![usize::MAX; d_out];
    for (idx, slot) in open_enters.iter_mut().enumerate().take(kept) {
        *slot = idx;
    }
    let mut wrapper_enters: Vec<usize> = Vec::new();
    let mut open_def_map: Vec<(usize, usize)> = Vec::new();

    let (mut cur_from, mut cur_to) = if kept == 0 {
        (0usize, input.events.len())
    } else {
        (kept, compiler.exits[kept - 1])
    };

    for (c, frame) in input.exit_frames.iter().enumerate().skip(kept) {
        let want = frame.kind.name();
        let kids = compiler.children(cur_from, cur_to);
        if let Some(&last_ch) = kids.last() {
            let last_name = compiler.name(last_ch);
            if last_name == want {
                open_enters[c] = last_ch;
            } else if matches!(last_name, Name::ListOrdered | Name::ListUnordered) {
                wrapper_enters.push(last_ch);
                if let Some(&sub_last) = compiler.inside(last_ch).last() {
                    open_enters[c] = sub_last;
                }
            } else if last_name == Name::DefinitionList {
                wrapper_enters.push(last_ch);
                if let Some(&def_item) = compiler.inside(last_ch).last() {
                    wrapper_enters.push(def_item);
                    if let Some(&body_last) = compiler
                        .inside(def_item)
                        .iter()
                        .rfind(|&&k| compiler.name(k) == Name::DefinitionBody)
                    {
                        open_enters[c] = body_last;
                        open_def_map.push((def_item, body_last));
                    }
                }
            }
        }
        let chosen = open_enters[c];
        debug_assert_ne!(chosen, usize::MAX, "expected open container enter event");
        cur_from = chosen + 1;
        cur_to = compiler.exits[chosen];
    }

    let resumed_code_enter = if matches!(input.entry_flow, FlowState::Raw(_)) {
        let (in_scope_from, in_scope_to) = if d_in == 0 {
            (0usize, input.events.len())
        } else {
            (d_in, compiler.exits[d_in - 1])
        };
        compiler
            .children(in_scope_from, in_scope_to)
            .into_iter()
            .find(|&ch| !between(compiler.name(ch)))
            .filter(|&ch| raw_lines::is_leaf(compiler.name(ch)))
    } else {
        None
    };

    let resumed_prose_enter = if input.entry_flow.text() {
        let (from, to) = if d_in == 0 {
            (0usize, input.events.len())
        } else {
            (d_in, compiler.exits[d_in - 1])
        };
        compiler
            .children(from, to)
            .into_iter()
            .find(|&ch| !between(compiler.name(ch)))
            .filter(|&ch| match input.entry_flow {
                FlowState::Line(LineLeaf::Heading(_)) => compiler.name(ch) == Name::HeadingAtx,
                FlowState::Line(LineLeaf::Title) => compiler.name(ch) == Name::Callout,
                _ => matches!(compiler.name(ch), Name::Paragraph | Name::HeadingSetext),
            })
    } else {
        None
    };

    let open_code_enter = if matches!(input.exit_flow, FlowState::Raw(_)) {
        compiler
            .children(cur_from, cur_to)
            .into_iter()
            .rfind(|&ch| raw_lines::is_leaf(compiler.name(ch)))
    } else {
        None
    };

    let mut skip_enters = vec![false; input.events.len()];
    for slot in skip_enters.iter_mut().take(d_in.min(input.events.len())) {
        *slot = true;
    }
    for &oe in &open_enters[kept..] {
        if oe < skip_enters.len() {
            skip_enters[oe] = true;
        }
    }
    for &we in &wrapper_enters {
        if we < skip_enters.len() {
            skip_enters[we] = true;
        }
    }

    // Also skip `ListOrdered` / `ListUnordered` / `DefinitionList` / `Table` / `CodeFenced`
    // directly inside any spine scope so `ScopeDriver` owns cross-tile assembly uniformly!
    let mut spine_spans: Vec<(usize, usize)> =
        Vec::with_capacity((d_in - kept) + (d_out - kept) + 2);
    if kept == 0 {
        spine_spans.push((0, input.events.len()));
    } else {
        spine_spans.push((kept, compiler.exits[kept - 1]));
    }
    for (enter, &exit_idx) in compiler.exits.iter().enumerate().take(d_in).skip(kept) {
        spine_spans.push((enter + 1, exit_idx));
    }
    for &oe in &open_enters[kept..] {
        if oe < input.events.len() {
            spine_spans.push((oe + 1, compiler.exits[oe]));
        }
    }
    for &(sr_from, sr_to) in &spine_spans {
        for ch in compiler.children(sr_from, sr_to) {
            let ch_name = compiler.name(ch);
            if matches!(
                ch_name,
                Name::ListOrdered | Name::ListUnordered | Name::DefinitionList
            ) {
                skip_enters[ch] = true;
                for sub in compiler.inside(ch) {
                    if matches!(compiler.name(sub), Name::ListItem | Name::DefinitionItem) {
                        skip_enters[sub] = true;
                    }
                }
            } else if matches!(ch_name, Name::Table) || raw_lines::is_leaf(ch_name) {
                skip_enters[ch] = true;
            }
        }
    }

    if !open_enters.is_empty() {
        let mut cut_exits = vec![false; input.events.len()];
        for &oe in &open_enters {
            if oe < compiler.exits.len() {
                cut_exits[compiler.exits[oe]] = true;
            }
        }
        compiler.cut_exits = cut_exits;
    }

    compiler.build_filtered(&skip_enters);

    let mut out: Vec<TileItem> = Vec::new();
    let mut tasks: Vec<SpineTask> = Vec::new();
    // The row of a table that the tile starts in: the first row here goes
    // on with it.
    let mut resumed_row = match input.entry_flow {
        FlowState::TableRow { sort, .. } => Some(sort),
        _ => None,
    };

    if kept == 0 {
        tasks.push(SpineTask::ScopeSlice {
            from: 0,
            to: input.events.len(),
        });
    } else {
        let kept_parent = kept - 1;
        let p_to = compiler.exits[kept_parent];
        tasks.push(SpineTask::ScopeSlice {
            from: kept,
            to: p_to,
        });
        if in_frames.get(kept_parent).map(|f| f.kind) == Some(Container::ListItem) {
            tasks.push(SpineTask::EmitItemStep {
                item_depth: kept_parent,
                from: kept,
                to: p_to,
            });
        }
    }

    while let Some(task) = tasks.pop() {
        match task {
            SpineTask::EmitItemStep {
                item_depth,
                from,
                to,
            } => {
                let (local_loose, has_block, has_blank) = compiler.eval_item_slice_step(from, to);
                out.push(TileItem::ItemStep {
                    item_depth,
                    local_loose,
                    has_block,
                    has_blank,
                });
            }
            SpineTask::EmitClose { enter, kind } => {
                out.push(TileItem::Close(compiler.build_close_tail(enter, kind)));
            }
            SpineTask::ScopeSlice { from, to } => {
                let kids = compiler.children(from, to);
                for ch in kids {
                    // 1. Closing inherited container (`kept <= ch < d_in`)
                    if ch >= kept && ch < d_in {
                        let ch_exit = compiler.exits[ch];
                        let ch_kind = in_frames[ch].kind;
                        if ch_exit + 1 < to {
                            tasks.push(SpineTask::ScopeSlice {
                                from: ch_exit + 1,
                                to,
                            });
                        }
                        tasks.push(SpineTask::EmitClose {
                            enter: ch,
                            kind: ch_kind,
                        });
                        tasks.push(SpineTask::ScopeSlice {
                            from: ch + 1,
                            to: ch_exit,
                        });
                        if ch_kind == Container::ListItem {
                            tasks.push(SpineTask::EmitItemStep {
                                item_depth: ch,
                                from: ch + 1,
                                to: ch_exit,
                            });
                        }
                        break;
                    }

                    // 2. Newly-opened persistent container `oe` (direct or wrapped in `List` / `DefinitionList`)
                    if let Some(open_pos) = open_enters[kept..]
                        .iter()
                        .position(|&oe| oe == ch)
                        .map(|p| kept + p)
                    {
                        let oe = ch;
                        let oe_exit = compiler.exits[oe];
                        out.push(TileItem::Open(compiler.build_direct_open_head(oe)));
                        if oe_exit + 1 < to {
                            tasks.push(SpineTask::ScopeSlice {
                                from: oe_exit + 1,
                                to,
                            });
                        }
                        tasks.push(SpineTask::ScopeSlice {
                            from: oe + 1,
                            to: oe_exit,
                        });
                        if input.exit_frames[open_pos].kind == Container::ListItem {
                            tasks.push(SpineTask::EmitItemStep {
                                item_depth: open_pos,
                                from: oe + 1,
                                to: oe_exit,
                            });
                        }
                        break;
                    }

                    if wrapper_enters.contains(&ch) {
                        let ch_name = compiler.name(ch);
                        if matches!(ch_name, Name::ListOrdered | Name::ListUnordered) {
                            let sub_items = compiler.inside(ch);
                            for li in sub_items {
                                if compiler.name(li) != Name::ListItem {
                                    continue;
                                }
                                if let Some(open_pos) = open_enters[kept..]
                                    .iter()
                                    .position(|&oe| oe == li)
                                    .map(|p| kept + p)
                                {
                                    let oe_exit = compiler.exits[li];
                                    out.push(TileItem::Open(compiler.build_open_list_item(li)));
                                    tasks.push(SpineTask::ScopeSlice {
                                        from: li + 1,
                                        to: oe_exit,
                                    });
                                    tasks.push(SpineTask::EmitItemStep {
                                        item_depth: open_pos,
                                        from: li + 1,
                                        to: oe_exit,
                                    });
                                    break;
                                }
                                out.push(TileItem::Node(
                                    compiler.build_list_item_tile_node(li, to),
                                ));
                            }
                            break;
                        }
                        if ch_name == Name::DefinitionList {
                            for di in compiler.inside(ch) {
                                if compiler.name(di) != Name::DefinitionItem {
                                    continue;
                                }
                                if let Some(&(_, open_body)) =
                                    open_def_map.iter().find(|&&(item_idx, _)| item_idx == di)
                                {
                                    let ob_exit = compiler.exits[open_body];
                                    compiler.definition_items(di, Some(open_body), &mut out);
                                    tasks.push(SpineTask::ScopeSlice {
                                        from: open_body + 1,
                                        to: ob_exit,
                                    });
                                    break;
                                }
                                compiler.definition_items(di, None, &mut out);
                            }
                            break;
                        }
                    }

                    // 3. Complete or piecewise construct inside `(from .. to)`!
                    let ch_name = compiler.name(ch);
                    if ch_name == Name::BlockIdentifierLine {
                        if compiler.item_paragraph == Some(ch) {
                            compiler.item_paragraph = None;
                            if let Some(id_ev) = compiler.child(ch, Name::BlockIdentifier) {
                                let start = compiler.start(id_ev);
                                out.push(TileItem::Node(TileNode::Block(Node::new(
                                    Kind::Paragraph { content: vec![] },
                                    compiler.span(start, compiler.end(ch)),
                                ))));
                            }
                        } else if let Some(anc_node) = compiler.build_anchor_tile_node(ch) {
                            out.push(TileItem::Node(anc_node));
                        }
                    } else if matches!(ch_name, Name::ListOrdered | Name::ListUnordered) {
                        for li in compiler.inside(ch) {
                            if compiler.name(li) == Name::ListItem {
                                out.push(TileItem::Node(
                                    compiler.build_list_item_tile_node(li, to),
                                ));
                            }
                        }
                    } else if ch_name == Name::DefinitionList {
                        for di in compiler.inside(ch) {
                            if compiler.name(di) == Name::DefinitionItem {
                                compiler.definition_items(di, None, &mut out);
                            }
                        }
                    } else if ch_name == Name::DefinitionBody {
                        out.push(TileItem::Node(compiler.build_peer_def_body_node(ch)));
                    } else if ch_name == Name::Table {
                        compiler.table_items(ch, &input, &mut resumed_row, &mut out);
                    } else if ch_name == Name::TableRow {
                        let before = resumed_row.take();
                        let count = entry_columns(&input);
                        compiler.row_items(ch, &input, (before, count), false, &mut out);
                    } else if resumed_code_enter == Some(ch) || open_code_enter == Some(ch) {
                        // Lines of a leaf that keeps them as written, with
                        // lines in other pieces.
                        let resumed = resumed_code_enter == Some(ch);
                        let open = open_code_enter == Some(ch);
                        let (node, text, sealed) = compiler.raw_lines(ch, resumed, open);
                        out.push(TileItem::Node(TileNode::Leaf {
                            node,
                            resumed,
                            seam: resumed && input.entry_mid,
                            open,
                            lines: LeafLines::Raw { text, sealed },
                        }));
                    } else if ch_name == Name::Callout {
                        // The title of a header that a tile starts or
                        // ends in is lines of text, as those of a heading
                        // are: the header is in the first of them.
                        let resumed = resumed_prose_enter == Some(ch);
                        let open = input.exit_mid && compiler.end(ch) == compiler.bytes.len();
                        if resumed || open {
                            out.push(TileItem::Node(TileNode::Leaf {
                                node: compiler.title_lines(ch),
                                resumed,
                                seam: resumed && input.entry_mid,
                                open,
                                lines: LeafLines::Text {
                                    host: TextHost::Title,
                                    bare: 0,
                                    lead: false,
                                    tail: false,
                                    ends: SpanEnds::default(),
                                    spans: Balance::default(),
                                    shared: Balance::default(),
                                    width: Width::default(),
                                    rest: 0,
                                    floor: false,
                                    mute: (false, false),
                                },
                            }));
                        }
                    } else if ch_name == Name::Frontmatter {
                        out.push(TileItem::Node(TileNode::Block(compiler.metadata(ch))));
                    } else if let Some(mut node) = compiler.block(ch) {
                        // Lines of a paragraph with lines in other tiles:
                        // the first block here when content was open where
                        // the tile starts, and a paragraph that holds the
                        // line ending at its end, which goes on. A heading
                        // of one line has its text in other tiles when a
                        // tile starts or ends in its line; its opening
                        // sequence is in the first of them.
                        let resumed = resumed_prose_enter == Some(ch);
                        if let (
                            true,
                            FlowState::Line(LineLeaf::Heading(rank)),
                            Kind::Heading { level, .. },
                        ) = (resumed, input.entry_flow, &mut node.kind)
                        {
                            *level = rank;
                        }
                        let cut = input.exit_mid && compiler.end(ch) == compiler.bytes.len();
                        let open = match input.exit_flow {
                            FlowState::Paragraph => {
                                ch_name == Name::Paragraph
                                    && (cut
                                        || compiler
                                            .end(ch)
                                            .checked_sub(1)
                                            .and_then(|at| compiler.bytes.get(at))
                                            .is_some_and(|byte| matches!(byte, b'\n' | b'\r')))
                            }
                            FlowState::Line(_) => cut && ch_name == Name::HeadingAtx,
                            _ => false,
                        };
                        if resumed || open {
                            out.push(TileItem::Node(TileNode::Leaf {
                                node,
                                resumed,
                                seam: resumed && input.entry_mid,
                                open,
                                lines: LeafLines::Text {
                                    host: TextHost::Leaf,
                                    bare: 0,
                                    lead: false,
                                    tail: false,
                                    ends: SpanEnds::default(),
                                    spans: Balance::default(),
                                    shared: Balance::default(),
                                    width: Width::default(),
                                    rest: 0,
                                    floor: false,
                                    mute: (false, false),
                                },
                            }));
                        } else {
                            out.push(TileItem::Node(TileNode::Block(node)));
                        }
                    }
                }
            }
        }
    }

    out
}

impl Compiler<'_> {
    /// The items of the table at `index`, as far as the tile has it: its
    /// head row, its delimiter row, and its rows. `resumed` is the row of
    /// the table that the tile starts in, which the first row here is.
    fn table_items(
        &mut self,
        index: usize,
        input: &TileCompileInput<'_>,
        resumed: &mut Option<RowSort>,
        out: &mut Vec<TileItem>,
    ) {
        let mut count = entry_columns(input);
        for part in self.inside(index) {
            if self.name(part) == Name::TableBody {
                for row in self.inside(part) {
                    if self.name(row) == Name::TableRow {
                        self.row_items(row, input, (None, count), false, out);
                    }
                }
            }
            if self.name(part) != Name::TableHead {
                continue;
            }
            let before = resumed.take();
            let span = Self::whole(self.lead(index), self.end(part));
            // The alignments that the cells of the delimiter row here tell.
            let flows: Arc<[Flow]> = self
                .child(part, Name::TableDelimiterRow)
                .map(|rule| rule_flows(&self.bytes[self.start(rule)..self.end(rule)]))
                .unwrap_or_default()
                .into();
            if before == Some(RowSort::Rule) {
                out.push(TileItem::Node(TileNode::TableRule {
                    rel_span: span,
                    flows,
                }));
                continue;
            }
            let Some(row) = self.child(part, Name::TableRow) else {
                continue;
            };
            if before.is_some() {
                self.row_items(row, input, (before, count), false, out);
                continue;
            }
            if self.open_row(row, input) {
                count = columns_of(input.exit_flow);
                self.row_items(row, input, (None, count), true, out);
            } else {
                // A head row has a cell for each column of its table.
                count = self
                    .inside(row)
                    .into_iter()
                    .filter(|cell| self.name(*cell) == Name::TableCell)
                    .count();
                let head = self.table_row(row, count);
                out.push(TileItem::Node(TileNode::TableStart {
                    rel_span: span,
                    flows,
                    head,
                }));
            }
        }
    }

    /// Whether the row at `index` goes on after the tile: the tile ends
    /// in it.
    fn open_row(&self, index: usize, input: &TileCompileInput<'_>) -> bool {
        input.exit_mid
            && matches!(
                input.exit_flow,
                FlowState::TableRow {
                    sort: RowSort::Head | RowSort::Body,
                    ..
                }
            )
            && self.end(index) == self.bytes.len()
    }

    /// The items of the row at `index`: a node when the tile has the whole
    /// row, and else its cells in the row that opens or closes here.
    /// `before` is the row that the tile starts in, when this is that row:
    /// how much cells of it are before is of the pieces before, so all of
    /// its cells here are told, and the walk that makes the row keeps those
    /// its table has a column for. Its table has `count` columns, and
    /// `head` tells that this is its head row.
    fn row_items(
        &mut self,
        index: usize,
        input: &TileCompileInput<'_>,
        (before, count): (Option<RowSort>, usize),
        head: bool,
        out: &mut Vec<TileItem>,
    ) {
        let open = self.open_row(index, input);
        if before.is_none() && !open {
            let node = self.table_row(index, count);
            out.push(TileItem::Node(TileNode::TableRow { node }));
            return;
        }
        if before.is_none() {
            out.push(TileItem::Open(OpenHead::TableRow {
                rel_start: self.lead(index),
                head,
                columns: count,
            }));
        }
        // The cell whose text the tile starts in, and the one whose text
        // it ends in: lines of a text leaf, as those of a paragraph are.
        let lead = before.is_some() && input.entry_flow.text();
        let cut = open && input.exit_flow.text();
        let (cells, tail) = self.row_cells(index, (before.is_some(), count), cut);
        let last = cells.len().checked_sub(1);
        for (at, node) in cells.into_iter().enumerate() {
            let resumed = lead && at == 0;
            let open = tail && Some(at) == last;
            out.push(TileItem::Node(if resumed || open {
                TileNode::Leaf {
                    node,
                    resumed,
                    seam: resumed,
                    open,
                    lines: LeafLines::Text {
                        host: TextHost::Leaf,
                        bare: 0,
                        lead: false,
                        tail: false,
                        ends: SpanEnds::default(),
                        spans: Balance::default(),
                        shared: Balance::default(),
                        width: Width::default(),
                        rest: 0,
                        floor: false,
                        mute: (false, false),
                    },
                }
            } else {
                TileNode::Block(node)
            }));
        }
        if !open {
            out.push(TileItem::Close(CloseTail::TableRow {
                rel_end: self.end(index),
            }));
        }
    }

    /// The HTML at `index`, of the lines that the text holds of it, and
    /// whether what closes a comment closes it here: it is `resumed` from
    /// lines before the text, and `open` to lines after it.
    fn html_lines(&self, index: usize, resumed: bool, open: bool) -> (Node, String, bool) {
        let mut literal = String::new();
        // Where the line starts that a line ending of it is before.
        let mut ended = None;
        let mut sequences = 0;
        for child in self.inside(index) {
            let name = self.name(child);
            if matches!(name, Name::HtmlFlowData | Name::HtmlCommentSequence) {
                literal.push_str(&self.value(child));
                ended = None;
                sequences += usize::from(name == Name::HtmlCommentSequence);
            } else if name == Name::LineEnding {
                literal.push('\n');
                ended = Some(self.end(child));
            }
        }
        // Its last line is a line of it, also when that line is empty.
        if !open && ended.is_none_or(|start| self.holds_line(index, start)) {
            literal.push('\n');
        }
        let end = if open {
            self.end(index)
        } else {
            self.stop(index)
        };
        let node = Node::new(
            Kind::HtmlBlock {
                literal: String::new(),
            },
            self.span(self.lead(index), end),
        );
        // The first lines hold the sequence that opens a comment.
        (
            node,
            literal,
            self.has_comments && sequences > usize::from(!resumed),
        )
    }

    /// The fence and line tokens of the leaf at `index`, which fences are
    /// around.
    fn fence_names(&self, index: usize) -> (Name, Name) {
        match self.name(index) {
            Name::FormulaFlow => (Name::FormulaFence, Name::FormulaChunk),
            Name::CommentFlow => (Name::CommentFence, Name::CommentChunk),
            Name::Frontmatter => (Name::FrontmatterFence, Name::FrontmatterChunk),
            _ => (Name::CodeFencedFence, Name::CodeFlowChunk),
        }
    }

    /// The leaf at `index`, which keeps its lines as written, of the lines
    /// that the tile holds of it: its node, which holds none of them,
    /// those lines, and whether its closing line is here. It is `resumed`
    /// from a piece before, and `open` to the one after.
    fn raw_lines(&self, index: usize, resumed: bool, open: bool) -> (Node, String, bool) {
        let name = self.name(index);
        if name == Name::CodeIndented {
            // No line closes it: no piece of it waits for one.
            let (node, lines) = self.indented_lines(index, resumed, open);
            return (node, lines, true);
        }
        if name == Name::HtmlFlow {
            return self.html_lines(index, resumed, open);
        }
        let (fence, chunk) = self.fence_names(index);
        let fences = self
            .inside(index)
            .into_iter()
            .filter(|child| self.name(*child) == fence)
            .count();
        let sealed = fences > usize::from(!resumed);
        let lines = self.fenced_literal_inner(index, fence, chunk, resumed, !open);
        let end = if open {
            self.end(index)
        } else {
            self.stop(index)
        };
        let span = self.span(self.lead(index), end);
        let formula = Kind::FormulaBlock {
            literal: String::new(),
        };
        let code = |info, language| Kind::CodeBlock {
            info,
            language,
            literal: String::new(),
            fenced: true,
            closed: sealed,
        };
        let (kind, anchor, attributes) = match name {
            Name::CommentFlow => (
                Kind::Comment {
                    literal: String::new(),
                },
                None,
                Attributes::default(),
            ),
            Name::Frontmatter => (
                Kind::Metadata {
                    fields: Box::default(),
                },
                None,
                Attributes::default(),
            ),
            Name::FormulaFlow => (formula, None, Attributes::default()),
            _ if resumed => (code(None, None), None, Attributes::default()),
            _ => {
                let (info, language, is_formula, anchor, attributes) = self.code_fence_head(index);
                let kind = if is_formula {
                    formula
                } else {
                    code(info, language)
                };
                (kind, anchor, attributes)
            }
        };
        let mut node = Node::new(kind, span);
        node.anchor = anchor;
        node.attributes = attributes;
        (node, lines, sealed)
    }

    fn list_item_prefix_meta(
        &self,
        item_enter: usize,
    ) -> (u8, Flavor, Option<u64>, Option<Delimiter>) {
        let prefix = self.child(item_enter, Name::ListItemPrefix);
        let marker_ev = prefix.and_then(|p| self.child(p, Name::ListItemMarker));
        let marker_byte = marker_ev.map_or(b'-', |m| self.bytes[self.start(m)]);
        match prefix.and_then(|p| self.child(p, Name::ListItemValue)) {
            Some(val_ev) => (
                marker_byte,
                Flavor::Ordered,
                Some(self.text(val_ev).parse::<u64>().unwrap_or(1)),
                Some(if marker_byte == b')' {
                    Delimiter::Parenthesis
                } else {
                    Delimiter::Period
                }),
            ),
            None => (marker_byte, Flavor::Bullet, None, None),
        }
    }

    fn tail_unfilled_blank_after(&self, from_exit: usize, scope_to: usize) -> bool {
        let mut idx = from_exit + 1;
        while idx < scope_to && idx < self.events.len() {
            let ev = &self.events[idx];
            if ev.kind == EventKind::Enter {
                if !item_between_token(ev.name) {
                    break;
                }
                if ev.name == Name::BlankLineEnding {
                    let exit_idx = self.exits[idx];
                    if exit_idx >= 2 && !infer_filled(self.events, exit_idx - 2) {
                        return true;
                    }
                    idx = exit_idx + 1;
                    continue;
                }
                idx = self.exits[idx] + 1;
            } else {
                idx += 1;
            }
        }
        false
    }

    fn eval_item_slice_step(&self, from: usize, to: usize) -> (bool, bool, bool) {
        let mut local_loose = false;
        let mut has_block = false;
        let mut seen_blank = false;
        for ch in self.children(from, to) {
            let ch_name = self.name(ch);
            if ch_name == Name::BlankLineEnding {
                let exit_idx = self.exits[ch];
                if exit_idx >= 2 && !infer_filled(self.events, exit_idx - 2) {
                    seen_blank = true;
                }
            } else if !item_between_token(ch_name) {
                has_block = true;
                if seen_blank {
                    local_loose = true;
                }
            }
        }
        (local_loose, has_block, seen_blank)
    }

    fn build_list_item_tile_node(&mut self, li: usize, outer_to: usize) -> TileNode {
        let (marker, flavor, start_value, delimiter) = self.list_item_prefix_meta(li);
        let item_loose = list_item_loose(self.events, &self.exits, li);
        let tail_blank = self.tail_unfilled_blank_after(self.exits[li], outer_to);
        let node = self.list_item(li);
        let list_parent = self.parents[li];
        let check_exit = if list_parent != usize::MAX
            && matches!(
                self.name(list_parent),
                Name::ListOrdered | Name::ListUnordered
            )
            && self.exits[li] + 1 == self.exits[list_parent]
        {
            self.exits[list_parent]
        } else {
            self.exits[li]
        };
        let rel_list_end = node
            .span
            .end
            .max(self.blank_tail(check_exit).unwrap_or_else(|| self.stop(li)));
        TileNode::ListItem {
            marker,
            flavor,
            start_value,
            delimiter,
            item_loose,
            tail_blank,
            rel_list_end,
            node,
        }
    }

    fn build_open_list_item(&mut self, li: usize) -> OpenHead {
        let (marker, flavor, start_value, delimiter) = self.list_item_prefix_meta(li);
        let status = self.status(li);
        let rel_start = self.lead(li);
        let mut anchor = self.named.remove(&li);
        if anchor.is_none() {
            if let Some(first_ch) = self.item_first(li) {
                if self.name(first_ch) == Name::BlockIdentifierLine {
                    if let Some(id_ev) = self.child(first_ch, Name::BlockIdentifier) {
                        let txt = self.text(id_ev);
                        anchor = Some(txt[1..txt.len() - 1].to_string());
                        self.item_paragraph = Some(first_ch);
                    }
                }
            }
        }
        OpenHead::ListItem {
            rel_start,
            marker,
            flavor,
            start_value,
            delimiter,
            status,
            anchor,
        }
    }

    fn def_body_lead_end(&self, body_enter: usize, fallback: usize) -> usize {
        let inside = self.inside(body_enter);
        let marker_pos = inside
            .iter()
            .position(|token| self.name(*token) == Name::DefinitionBodyPrefix);
        marker_pos
            .and_then(|at| inside.get(at + 1))
            .filter(|space| self.name(**space) == Name::SpaceOrTab)
            .map_or(fallback, |space| self.end(*space))
    }

    /// The items of the definition at `item`: its term with its first
    /// body, and each body after that as a peer of it; `open` is the body
    /// that goes on past the tile, which the items end with.
    fn definition_items(&mut self, item: usize, open: Option<usize>, out: &mut Vec<TileItem>) {
        let mut rel_term = Vec::new();
        let mut compact = true;
        let mut rel_start = self.start(item);
        let mut end = rel_start;
        let mut first = true;
        for child in self.inside(item) {
            match self.name(child) {
                Name::DefinitionTerm => {
                    rel_start = self.lead(child);
                    end = self.end(child);
                    rel_term = self.content(child);
                }
                Name::BlankLineEnding if first => compact = false,
                Name::DefinitionBody if first => {
                    first = false;
                    if open == Some(child) {
                        let lead = self.def_body_lead_end(child, end);
                        out.push(TileItem::Open(OpenHead::Definition {
                            rel_start,
                            rel_min_end: end.max(lead),
                            rel_term: core::mem::take(&mut rel_term),
                            compact,
                        }));
                        return;
                    }
                    let content = self.block_content(child);
                    let last = content.last().map_or_else(|| self.last(child).1, Node::end);
                    let lead = self.def_body_lead_end(child, last);
                    out.push(TileItem::Node(TileNode::Definition(Node::new(
                        Kind::Definition {
                            term: core::mem::take(&mut rel_term),
                            bodies: vec![content],
                            compact,
                        },
                        Self::whole(rel_start, end.max(last).max(lead)),
                    ))));
                }
                Name::DefinitionBody => {
                    if open == Some(child) {
                        out.push(TileItem::Open(self.build_direct_open_head(child)));
                        return;
                    }
                    out.push(TileItem::Node(self.build_peer_def_body_node(child)));
                }
                _ => {}
            }
        }
    }

    fn build_peer_def_body_node(&mut self, body_enter: usize) -> TileNode {
        let content = self.block_content(body_enter);
        let last = content
            .last()
            .map_or_else(|| self.last(body_enter).1, Node::end);
        let lead = self.def_body_lead_end(body_enter, last);
        TileNode::PeerDefBody {
            rel_start: self.start(body_enter),
            rel_end: last.max(lead),
            content,
        }
    }

    fn build_direct_open_head(&mut self, enter: usize) -> OpenHead {
        match self.name(enter) {
            Name::BlockQuote => {
                let rel_start = self.lead(enter);
                let header = self.child(enter, Name::Callout);
                let (variant, collapsed, rel_title) = match header {
                    Some(h) => self.callout(h),
                    None => (None, None, None),
                };
                let mut holder = Node::new(Kind::ThematicBreak, Bounds::new(0, 0));
                if let Some(attr_ev) = header.and_then(|h| self.child(h, Name::Attributes)) {
                    self.attributes(attr_ev, &mut holder);
                }
                if let Some(attr_ev) = self.child(enter, Name::Attributes) {
                    self.attributes(attr_ev, &mut holder);
                }
                OpenHead::Callout {
                    rel_start,
                    variant,
                    collapsed,
                    rel_title,
                    anchor: core::mem::take(&mut holder.anchor),
                    attributes: core::mem::take(&mut holder.attributes),
                }
            }
            Name::ListItem => self.build_open_list_item(enter),
            Name::DirectiveContainer => {
                let rel_start = self.lead(enter);
                let fence = self
                    .child(enter, Name::DirectiveContainerFence)
                    .filter(|f| self.child(*f, Name::DirectiveNameText).is_some());
                let (name, rel_label) =
                    fence.map_or((String::new(), None), |f| self.directive_head(f));
                let mut holder = Node::new(Kind::ThematicBreak, Bounds::new(0, 0));
                if let Some(f) = fence {
                    if let Some(attr_ev) = self.child(f, Name::Attributes) {
                        self.attributes(attr_ev, &mut holder);
                    }
                }
                if let Some(attr_ev) = self.child(enter, Name::Attributes) {
                    self.attributes(attr_ev, &mut holder);
                }
                OpenHead::Directive {
                    rel_start,
                    name,
                    rel_label,
                    anchor: core::mem::take(&mut holder.anchor),
                    attributes: core::mem::take(&mut holder.attributes),
                }
            }
            Name::FootnoteDefinition => {
                let rel_start = self.lead(enter);
                let label = self
                    .child(enter, Name::FootnoteDefinitionPrefix)
                    .and_then(|p| self.child(p, Name::FootnoteDefinitionLabel))
                    .and_then(|l| self.child(l, Name::FootnoteDefinitionLabelText))
                    .map(|s| self.label(s));
                OpenHead::Footnote { rel_start, label }
            }
            Name::DefinitionBody => {
                let fallback = self.last(enter).1;
                let rel_min_end = self.def_body_lead_end(enter, fallback);
                OpenHead::PeerDefBody {
                    rel_start: self.start(enter),
                    rel_min_end,
                }
            }
            other => unreachable!("unexpected open container event: {:?}", other),
        }
    }

    fn build_close_tail(&self, enter: usize, kind: Container) -> CloseTail {
        match kind {
            Container::BlockQuote => CloseTail::Callout {
                rel_end: self.stop(enter),
            },
            Container::ListItem => {
                let (last, content_end) = self.last(enter);
                let rel_item_end = self.blank_tail(last).unwrap_or(content_end);
                let rel_list_end = rel_item_end.max(
                    self.blank_tail(self.exits[enter])
                        .unwrap_or_else(|| self.stop(enter)),
                );
                let parent_enter = self.parents[enter];
                let scope_to = if parent_enter == usize::MAX {
                    self.events.len()
                } else {
                    self.exits[parent_enter]
                };
                let tail_blank = self.tail_unfilled_blank_after(self.exits[enter], scope_to);
                CloseTail::ListItem {
                    rel_item_end,
                    rel_list_end,
                    tail_blank,
                }
            }
            Container::Directive => {
                let has_close_fence = self.inside(enter).into_iter().any(|ch| {
                    self.name(ch) == Name::DirectiveContainerFence
                        && self.child(ch, Name::DirectiveNameText).is_none()
                });
                let rel_end = if has_close_fence {
                    self.last(enter).1
                } else {
                    self.stop(enter)
                };
                CloseTail::Directive {
                    rel_end,
                    fence_closed: has_close_fence,
                }
            }
            Container::FootnoteDefinition => CloseTail::Footnote {
                rel_end: self.note_end(enter),
            },
            Container::DefinitionBody => CloseTail::DefBody {
                rel_end: self.body_end(enter),
            },
        }
    }

    /// Where the footnote definition at `index` ends: after its last
    /// block, or after the blank lines it holds past that.
    fn note_end(&self, index: usize) -> usize {
        let (last, content_end) = self.last(index);
        self.blank_tail(last).unwrap_or(content_end)
    }

    /// Where the last block of the definition body at `index` ends. A
    /// footnote definition holds the line ending after its last line, and
    /// ends before it: a body whose last block is one ends where it does.
    /// So does a body whose last block is a definition list, or a body
    /// of one that goes on from the tile before: it ends where the last
    /// body of the last definition does.
    fn body_end(&self, index: usize) -> usize {
        let mut body = index;
        loop {
            let found = self
                .inside(body)
                .into_iter()
                .rfind(|child| !between(self.name(*child)));
            let Some(child) = found else {
                return self.start(body);
            };
            // A body that goes on from the tile before is in the body
            // with no list around it.
            let inner = match self.name(child) {
                Name::DefinitionBody => Some(child),
                Name::DefinitionList => {
                    self.inside(child).into_iter().next_back().and_then(|item| {
                        self.inside(item)
                            .into_iter()
                            .rfind(|part| self.name(*part) == Name::DefinitionBody)
                    })
                }
                _ => None,
            };
            match inner {
                Some(inner) => body = inner,
                None if self.name(child) == Name::FootnoteDefinition => {
                    return self.note_end(child);
                }
                None => return self.stop(child),
            }
        }
    }

    fn build_anchor_tile_node(&self, index: usize) -> Option<TileNode> {
        let identifier = self.child(index, Name::BlockIdentifier)?;
        let text = self.text(identifier);
        let (start, end) = (self.start(identifier), self.end(identifier));
        let rel_id_span = self.span(start, end);
        let rel_line_span = self.span(start, self.end(index));
        let id = text[1..text.len() - 1].to_string();

        let mut cur = start;
        let mut quotes: u16 = 0;
        while cur > 0 && !matches!(self.bytes[cur - 1], b'\n' | b'\r') {
            cur -= 1;
            if self.bytes[cur] == b'>' {
                quotes = quotes.saturating_add(1);
            }
        }
        let local_blank_before = if cur > 0 {
            Some(self.blank_before(start))
        } else {
            None
        };
        Some(TileNode::AnchorLine {
            rel_id_span,
            rel_line_span,
            id,
            quotes_before: quotes,
            local_blank_before,
        })
    }
}
