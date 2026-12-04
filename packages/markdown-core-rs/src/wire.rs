//! The MCB4 wire message of a document (`docs/architecture/wire-format.md`).
//!
//! A binding that holds no Rust values (Kotlin over JNI, ES over
//! WebAssembly, Swift over the C ABI) receives a parse as one byte message
//! and builds its own immutable tree from it. Records are written in
//! post-order: a node's node-valued fields, field after field in the
//! contract's order, then the node's own record carrying their counts. The
//! walk is an explicit stack, so neither the encoder nor a reader recurses.

use crate::ast::Bounds;
use crate::ast::{
    Delimiter, Destination, Dimensions, Fields, Flavor, Flow, Item, Kind, Mode, Node, Note,
    Placement, Referent, Scalar, Status, Value,
};
use crate::session::{
    Class, ContainerProps, Edit, EditDiff, MarkRole, MarkState, Partner, ProfileError,
    SessionError, SourceText, TileNodes, Token, TokenOwner, Unit,
};
use crate::util::classes::normalize_label;

/// The magic of a message.
pub const MARK: &[u8; 4] = b"MCB4";
/// The status of a message that holds a document.
const DOCUMENT: u8 = 0;
/// The status of a failure message.
const FAILURE: u8 = 1;
/// The status of a message that holds a session [`EditDiff`].
const DIFF: u8 = 2;
/// The status of a message that holds a session's UTF-8 source text.
const TEXT: u8 = 3;
/// The status of a message that holds the tokens of a tile.
const TOKENS: u8 = 4;
/// The status of a message that holds the nodes of a tile.
const NODES: u8 = 5;
/// The failure a message reports when an offset or document size is out of bounds.
pub const BOUNDS: u32 = 2;
/// The failure a message reports when a session edit's `base_revision` is stale.
pub const STALE: u32 = 4;
/// The failure a message reports when an edit batch overlaps, inverts order, or is malformed.
pub const BAD_EDIT: u32 = 5;
/// The failure a message reports when a session handle is closed.
pub const CLOSED: u32 = 6;

/// The failure a message reports when a profile is refused: the failure's
/// `u32` is followed by which refusal it is and the two codes it names.
pub const PROFILE: u32 = 7;

/// The message of `source`: its document, or a failure.
pub fn parse(source: &str) -> Vec<u8> {
    let document = crate::parse(source);
    encode(&document).unwrap_or_else(|| failure(BOUNDS))
}

/// A failure message with `status`.
pub fn failure_wire(status: u32) -> Vec<u8> {
    failure(status)
}

/// A failure message corresponding to `err`.
pub fn error_wire(err: &SessionError) -> Vec<u8> {
    match err {
        SessionError::OutOfBounds { .. } | SessionError::NotCharBorder { .. } => failure(BOUNDS),
        SessionError::StaleRevision { .. } => failure(STALE),
        SessionError::EditOverlap { .. }
        | SessionError::BorderInsert { .. }
        | SessionError::Unimplemented => failure(BAD_EDIT),
        SessionError::InvalidProfile(refusal) => profile_failure(refusal),
    }
}

/// A failure message for a refused profile (`status = 1`, failure `7`):
/// `u8` which refusal (`1` a feature without one it requires, `2` a feature
/// both enabled and disabled, `3` a feature code that names none, `4` a base
/// code that names none, `0` a refusal of custom rules, which no host across
/// the C ABI can cause), then two `u16`: the feature and the one it lacks,
/// or the code refused and `0`.
pub fn profile_failure(refusal: &ProfileError) -> Vec<u8> {
    let (which, first, second) = match refusal {
        ProfileError::AbsentFeature { feature, absent } => (1, feature.code(), absent.code()),
        ProfileError::ContradictedFeature(feature) => (2, feature.code(), 0),
        ProfileError::UnknownFeature(code) => (3, *code, 0),
        ProfileError::UnknownBase(code) => (4, u16::from(*code), 0),
        ProfileError::DuplicateRule(_)
        | ProfileError::AbsentRequired { .. }
        | ProfileError::OrderLoop(_)
        | ProfileError::UnorderedConflict { .. } => (0, 0, 0),
    };
    let mut out = Out::new(FAILURE);
    out.u32(PROFILE);
    out.u8(which);
    out.bytes.extend_from_slice(&first.to_le_bytes());
    out.bytes.extend_from_slice(&second.to_le_bytes());
    out.seal().expect("a failure message fits")
}

/// Encode the tokens of the tile at `bounds` into an `MCB4` message
/// (`status = 4`), each offset in `unit`.
pub fn encode_tile_tokens(
    bounds: Bounds,
    tokens: &[Token],
    text: SourceText<'_>,
    unit: Unit,
) -> Vec<u8> {
    let mut out = Out::new(TOKENS);
    out.bounds(bounds, text, unit);
    out.count(tokens.len());
    for token in tokens {
        out.bounds(token.bounds, text, unit);
        let (class, mark) = match token.class {
            Class::Content => (0, None),
            Class::Delimiter(mark) => (1, Some(mark)),
            Class::Prefix => (2, None),
            Class::Space => (3, None),
            Class::Literal => (4, None),
        };
        out.u8(class);
        if let Some(mark) = mark {
            out.u8(match mark.role {
                MarkRole::Open => 0,
                MarkRole::Close => 1,
                MarkRole::Inner => 2,
            });
            out.u8(match mark.state {
                MarkState::Paired => 0,
                MarkState::Unclosed => 1,
                MarkState::Unmatched => 2,
                MarkState::Unresolved => 3,
            });
            match mark.partner {
                None => out.u8(0),
                Some(Partner::Local(index)) => {
                    out.u8(1);
                    out.u32(index);
                }
                Some(Partner::Container(depth)) => {
                    out.u8(2);
                    out.u32(u32::from(depth));
                }
            }
        }
        match token.owner {
            TokenOwner::Node(ordinal) => {
                out.u8(0);
                out.u32(ordinal);
            }
            TokenOwner::Container(depth) => {
                out.u8(1);
                out.u32(u32::from(depth));
            }
            TokenOwner::Tile => out.u8(2),
        }
    }
    out.seal().unwrap_or_else(|| failure(BOUNDS))
}

/// Encode what a tile adds to the document into an `MCB4` message
/// (`status = 5`), each offset in `unit`: the tile, its containers, where
/// each node is, its share of a fenced block, then its nodes as the records
/// and tables of a document whose content they are.
pub fn encode_tile_nodes(mut tile: TileNodes, text: SourceText<'_>, unit: Unit) -> Vec<u8> {
    let mut out = Out::new(NODES);
    out.bounds(tile.bounds, text, unit);
    out.count(tile.path.len());
    for head in &tile.path {
        out.props(&head.props);
        out.opt_text(head.anchor.as_deref());
        out.attributes(&head.attributes);
        out.bool(head.opener.is_some());
        if let Some(opener) = head.opener {
            out.bounds(opener.bounds, text, unit);
            out.u32(opener.head_nodes);
        }
    }
    out.bool(tile.piece.is_some());
    if let Some(piece) = &tile.piece {
        out.bounds(piece.bounds, text, unit);
        out.text(&piece.literal);
    }
    // The spans of the nodes, in `unit`.
    let mut over = false;
    let mut left: Vec<&mut Node> = tile.nodes.iter_mut().collect();
    while let Some(node) = left.pop() {
        match text.bounds_in(node.span, unit) {
            Ok(span) => node.span = span,
            Err(_) => over = true,
        }
        left.extend(node.owned_mut());
    }
    let span = text.bounds_in(tile.bounds, unit).unwrap_or(tile.bounds);
    let document = Node {
        span,
        anchor: None,
        attributes: crate::ast::Attributes::default(),
        kind: Kind::Document {
            metadata: None,
            content: core::mem::take(&mut tile.nodes),
        },
    };
    out.over |= over;
    out.document(&document);
    out.seal().unwrap_or_else(|| failure(BOUNDS))
}

/// Encode a committed [`EditDiff`] into an `MCB4` message (`status = 2`).
///
/// Each offset is in `unit`: one of the text before the edit is counted in
/// `before`, and one of the text after it in `after`.
pub fn encode_diff(
    diff: &EditDiff,
    before: SourceText<'_>,
    after: SourceText<'_>,
    unit: Unit,
) -> Vec<u8> {
    let mut out = Out::new(DIFF);
    out.u64(diff.base_revision.0);
    out.u64(diff.new_revision.0);
    out.count(diff.text_edits.len());
    for edit in &diff.text_edits {
        out.bounds(edit.old_range, before, unit);
        out.bounds(edit.new_range, after, unit);
    }
    out.count(diff.tiles.len());
    for tile in &diff.tiles {
        out.u64(tile.owner.0);
        out.bool(tile.before.is_some());
        if let Some(old) = tile.before {
            out.bounds(old, before, unit);
        }
        // A tile that is has a part that reads otherwise.
        out.bool(tile.after.is_some());
        if let (Some(new), Some(part)) = (tile.after, tile.touched) {
            out.bounds(new, after, unit);
            out.bounds(part, after, unit);
        }
        out.u8(tile.causes.bits());
    }
    out.seal().unwrap_or_else(|| failure(BOUNDS))
}

/// Encode a session's current UTF-8 text into an `MCB4` message (`status = 3`).
pub fn encode_text(text: &str) -> Vec<u8> {
    let mut out = Out::new(TEXT);
    out.text(text);
    out.seal().unwrap_or_else(|| failure(BOUNDS))
}

/// Decode a batch of [`Edit`]s from a host edit buffer.
///
/// # Errors
///
/// Returns [`SessionError::Unimplemented`] if the wire payload is malformed or truncated,
/// or [`SessionError::OutOfBounds`] if an offset overflows `usize`.
pub fn decode_edits(bytes: &[u8]) -> Result<Vec<Edit>, SessionError> {
    let read_u32 = |buf: &[u8], cur: &mut usize| -> Result<u32, SessionError> {
        let end = cur.checked_add(4).ok_or(SessionError::Unimplemented)?;
        let part = buf.get(*cur..end).ok_or(SessionError::Unimplemented)?;
        *cur = end;
        Ok(u32::from_le_bytes([part[0], part[1], part[2], part[3]]))
    };
    let read_u64 = |buf: &[u8], cur: &mut usize| -> Result<u64, SessionError> {
        let end = cur.checked_add(8).ok_or(SessionError::Unimplemented)?;
        let part = buf.get(*cur..end).ok_or(SessionError::Unimplemented)?;
        *cur = end;
        Ok(u64::from_le_bytes([
            part[0], part[1], part[2], part[3], part[4], part[5], part[6], part[7],
        ]))
    };

    let mut cursor = 0usize;
    let count = read_u32(bytes, &mut cursor)? as usize;
    let mut edits = Vec::with_capacity(count.min(1024));
    for _ in 0..count {
        let start_u64 = read_u64(bytes, &mut cursor)?;
        let end_u64 = read_u64(bytes, &mut cursor)?;
        let text_len = read_u32(bytes, &mut cursor)? as usize;
        let slice_end = cursor
            .checked_add(text_len)
            .ok_or(SessionError::Unimplemented)?;
        let slice = bytes
            .get(cursor..slice_end)
            .ok_or(SessionError::Unimplemented)?;
        cursor = slice_end;
        let Ok(start) = usize::try_from(start_u64) else {
            return Err(SessionError::OutOfBounds {
                range: crate::ast::Bounds::new(usize::MAX, usize::MAX),
                len: 0,
            });
        };
        let Ok(end) = usize::try_from(end_u64) else {
            return Err(SessionError::OutOfBounds {
                range: crate::ast::Bounds::new(start, usize::MAX),
                len: 0,
            });
        };
        let text = String::from_utf8_lossy(slice).into_owned();
        edits.push(Edit {
            range: crate::ast::Bounds::new(start, end),
            text,
        });
    }
    if cursor != bytes.len() {
        return Err(SessionError::Unimplemented);
    }
    Ok(edits)
}

/// A failure message with `status`.
fn failure(status: u32) -> Vec<u8> {
    let mut out = Out::new(FAILURE);
    out.u32(status);
    out.seal().expect("a failure message fits")
}

/// The message of `document`, or none when it outgrows a `u32` length.
pub fn encode(document: &Node) -> Option<Vec<u8>> {
    let mut out = Out::new(DOCUMENT);
    out.document(document);
    out.seal()
}

/// What the walk does next.
enum Step<'a> {
    /// Schedule a node's fields, then its record.
    Visit(&'a Node),
    /// Write a node's record, with its id; its fields are written.
    Record(&'a Node, u64),
    /// Visit the node of a sequence at the index, then the ones after it.
    Nodes(&'a [Node], usize),
    /// Visit the nodes of a definition's body at the index, then the bodies
    /// after it.
    Bodies(&'a [Vec<Node>], usize),
}

/// A node-valued field.
enum Field<'a> {
    One(Option<&'a Node>),
    Nodes(&'a [Node]),
    Bodies(&'a [Vec<Node>]),
}

/// The node-valued fields of `node`, in the contract's order.
fn node_fields<'a>(node: &'a Node, fields: &mut Vec<Field<'a>>) {
    match &node.kind {
        Kind::Document { metadata, content } => {
            fields.push(Field::One(metadata.as_deref()));
            fields.push(Field::Nodes(content));
        }
        Kind::Callout { title, content, .. } => {
            fields.push(Field::Nodes(title.as_deref().unwrap_or(&[])));
            fields.push(Field::Nodes(content));
        }
        // The head and content rows are one sequence the record
        // partitions.
        Kind::Table { head, content, .. } => {
            fields.push(Field::Nodes(head));
            fields.push(Field::Nodes(content));
        }
        Kind::DirectiveBlock { label, content, .. } => {
            fields.push(Field::One(label.as_deref()));
            fields.push(Field::Nodes(content));
        }
        Kind::Directive { label, .. } => fields.push(Field::One(label.as_deref())),
        Kind::Definition { term, bodies, .. } => {
            fields.push(Field::Nodes(term));
            fields.push(Field::Bodies(bodies));
        }
        Kind::Citation {
            referent,
            prefix,
            suffix,
        } => {
            // The referent's inline note, when it owns one, then the
            // affixes.
            fields.push(Field::One(match referent {
                Referent::Footnote(Note::Inline(inline)) => Some(inline),
                _ => None,
            }));
            fields.push(Field::Nodes(prefix));
            fields.push(Field::Nodes(suffix));
        }
        Kind::Paragraph { content }
        | Kind::Heading { content, .. }
        | Kind::ListItem { content, .. }
        | Kind::TableCell { content }
        | Kind::DirectiveLabel { content }
        | Kind::Emphasis { content }
        | Kind::Strong { content }
        | Kind::Strikethrough { content }
        | Kind::Mark { content }
        | Kind::Insertion { content }
        | Kind::Span { content }
        | Kind::Superscript { content }
        | Kind::Subscript { content }
        | Kind::Link { content, .. }
        | Kind::Embed { content, .. }
        | Kind::Footnote { content, .. } => fields.push(Field::Nodes(content)),
        Kind::List { items, .. } => fields.push(Field::Nodes(items)),
        Kind::TableRow { cells } => fields.push(Field::Nodes(cells)),
        Kind::Cite { citations } => fields.push(Field::Nodes(citations)),
        Kind::DefinitionList { definitions } => fields.push(Field::Nodes(definitions)),
        Kind::ThematicBreak
        | Kind::CodeBlock { .. }
        | Kind::HtmlBlock { .. }
        | Kind::FormulaBlock { .. }
        | Kind::Text { .. }
        | Kind::SoftBreak
        | Kind::LineBreak
        | Kind::Code { .. }
        | Kind::Html { .. }
        | Kind::Formula { .. }
        | Kind::Comment { .. }
        | Kind::Topic { .. }
        | Kind::CrossLink { .. }
        | Kind::CrossEmbed { .. }
        | Kind::Metadata { .. }
        | Kind::Reference { .. } => {}
    }
}

/// The wire ordinal of a kind: its place in the contract's kinds, from 1.
fn ordinal(kind: &Kind) -> u8 {
    match kind {
        Kind::Document { .. } => 1,
        Kind::Callout { .. } => 2,
        Kind::Paragraph { .. } => 3,
        Kind::Heading { .. } => 4,
        Kind::ThematicBreak => 5,
        Kind::List { .. } => 6,
        Kind::ListItem { .. } => 7,
        Kind::CodeBlock { .. } => 8,
        Kind::HtmlBlock { .. } => 9,
        Kind::FormulaBlock { .. } => 10,
        Kind::Table { .. } => 11,
        Kind::DirectiveBlock { .. } => 12,
        Kind::Text { .. } => 13,
        Kind::SoftBreak => 14,
        Kind::LineBreak => 15,
        Kind::Code { .. } => 16,
        Kind::Html { .. } => 17,
        Kind::Formula { .. } => 18,
        Kind::Emphasis { .. } => 19,
        Kind::Strong { .. } => 20,
        Kind::Strikethrough { .. } => 21,
        Kind::Link { .. } => 22,
        Kind::Embed { .. } => 23,
        Kind::Directive { .. } => 24,
        Kind::Cite { .. } => 25,
        Kind::TableRow { .. } => 26,
        Kind::TableCell { .. } => 27,
        Kind::DirectiveLabel { .. } => 28,
        Kind::Comment { .. } => 29,
        Kind::CrossLink { .. } => 30,
        Kind::Mark { .. } => 31,
        Kind::CrossEmbed { .. } => 32,
        Kind::Insertion { .. } => 33,
        Kind::Span { .. } => 34,
        Kind::Superscript { .. } => 35,
        Kind::Subscript { .. } => 36,
        Kind::DefinitionList { .. } => 37,
        Kind::Definition { .. } => 38,
        Kind::Citation { .. } => 39,
        Kind::Footnote { .. } => 40,
        Kind::Metadata { .. } => 41,
        Kind::Reference { .. } => 42,
        Kind::Topic { .. } => 43,
    }
}

/// The document's footnotes and References, by id and source start.
#[derive(Default)]
struct Tables {
    footnotes: Vec<(usize, u64)>,
    references: Vec<(usize, u64, String)>,
}

impl Tables {
    fn record(&mut self, node: &Node, id: u64) {
        match &node.kind {
            Kind::Footnote { .. } => self.footnotes.push((node.start(), id)),
            Kind::Reference { label, .. } => {
                self.references
                    .push((node.start(), id, normalize_label(label)));
            }
            _ => {}
        }
    }

    /// The footnote table and the Reference table, each the ids in source
    /// order, then the reference label table: each normalized label of a
    /// Reference, in byte order, with the first Reference in source order
    /// that declares it.
    fn write(mut self, out: &mut Out) {
        self.footnotes.sort_by_key(|&(start, _)| start);
        self.references.sort_by_key(|&(start, _, _)| start);
        out.count(self.footnotes.len());
        for (_, id) in &self.footnotes {
            out.u64(*id);
        }
        out.count(self.references.len());
        for (_, id, _) in &self.references {
            out.u64(*id);
        }
        // The first Reference in source order wins its label.
        let mut known = std::collections::HashSet::new();
        let mut labels: Vec<(&str, u64)> = vec![];
        for (_, id, label) in &self.references {
            if known.insert(label.as_str()) {
                labels.push((label, *id));
            }
        }
        labels.sort_by(|a, b| a.0.as_bytes().cmp(b.0.as_bytes()));
        out.count(labels.len());
        for (label, id) in labels {
            out.text(label);
            out.u64(id);
        }
    }
}

/// A message being written.
struct Out {
    bytes: Vec<u8>,
    /// A count or a length outgrew a `u32`.
    over: bool,
}

impl Out {
    fn new(status: u8) -> Out {
        let mut out = Out {
            bytes: Vec::with_capacity(1024),
            over: false,
        };
        out.bytes.extend_from_slice(MARK);
        out.u32(0);
        out.u8(status);
        out
    }

    /// The message, its length written, or none when it outgrew a `u32`.
    fn seal(mut self) -> Option<Vec<u8>> {
        let size = u32::try_from(self.bytes.len())
            .ok()
            .filter(|_| !self.over)?;
        self.bytes[4..8].copy_from_slice(&size.to_le_bytes());
        Some(self.bytes)
    }

    /// The records of `document` in post-order, then its tables.
    fn document(&mut self, document: &Node) {
        let mut tables = Tables::default();
        let mut stack = vec![Step::Visit(document)];
        // Ids number the nodes from 1 in canonical walk order, as they enter.
        let mut next = 0;
        while let Some(step) = stack.pop() {
            match step {
                Step::Visit(node) => {
                    next += 1;
                    stack.push(Step::Record(node, next));
                    let mut fields = vec![];
                    node_fields(node, &mut fields);
                    for field in fields.into_iter().rev() {
                        match field {
                            Field::One(Some(node)) => stack.push(Step::Visit(node)),
                            Field::Nodes(nodes) if !nodes.is_empty() => {
                                stack.push(Step::Nodes(nodes, 0));
                            }
                            Field::Bodies(bodies) if !bodies.is_empty() => {
                                stack.push(Step::Bodies(bodies, 0));
                            }
                            _ => {}
                        }
                    }
                }
                Step::Nodes(nodes, index) => {
                    if index + 1 < nodes.len() {
                        stack.push(Step::Nodes(nodes, index + 1));
                    }
                    stack.push(Step::Visit(&nodes[index]));
                }
                Step::Bodies(bodies, index) => {
                    if index + 1 < bodies.len() {
                        stack.push(Step::Bodies(bodies, index + 1));
                    }
                    if !bodies[index].is_empty() {
                        stack.push(Step::Nodes(&bodies[index], 0));
                    }
                }
                Step::Record(node, id) => {
                    tables.record(node, id);
                    self.record(node, id);
                }
            }
        }
        tables.write(self);
    }

    fn attributes(&mut self, attributes: &crate::ast::Attributes) {
        self.count(attributes.classes.len());
        for class in &attributes.classes {
            self.text(class);
        }
        self.count(attributes.records.len());
        for record in &attributes.records {
            self.text(&record.name);
            self.text(&record.value);
        }
    }

    fn flavor(&mut self, flavor: Flavor) {
        self.u8(match flavor {
            Flavor::Bullet => 0,
            Flavor::Ordered => 1,
        });
    }

    fn delimiter(&mut self, delimiter: Option<Delimiter>) {
        self.bool(delimiter.is_some());
        if let Some(delimiter) = delimiter {
            self.u8(match delimiter {
                Delimiter::Period => 0,
                Delimiter::Parenthesis => 1,
            });
        }
    }

    fn status(&mut self, status: Option<Status>) {
        self.bool(status.is_some());
        if let Some(status) = status {
            self.u8(match status {
                Status::Open => 0,
                Status::Done => 1,
                Status::Question => 2,
                Status::Cancelled => 3,
            });
        }
    }

    fn columns(&mut self, columns: &[Flow]) {
        self.count(columns.len());
        for column in columns {
            self.u8(match column {
                Flow::None => 0,
                Flow::Left => 1,
                Flow::Center => 2,
                Flow::Right => 3,
            });
        }
    }

    /// The fields of a container that are not nodes: `u8` which container,
    /// then its fields as its node's record writes them.
    fn props(&mut self, props: &ContainerProps) {
        match props {
            ContainerProps::Callout { variant, collapsed } => {
                self.u8(0);
                self.opt_text(variant.as_deref());
                self.bool(collapsed.is_some());
                if let Some(collapsed) = collapsed {
                    self.bool(*collapsed);
                }
            }
            ContainerProps::List {
                flavor,
                start,
                delimiter,
                tight,
            } => {
                self.u8(1);
                self.flavor(*flavor);
                self.opt_int(start.map(|start| i64::try_from(start).unwrap_or(i64::MAX)));
                self.delimiter(*delimiter);
                self.bool(*tight);
            }
            ContainerProps::ListItem { status } => {
                self.u8(2);
                self.status(*status);
            }
            ContainerProps::Table { columns } => {
                self.u8(3);
                self.columns(columns);
            }
            ContainerProps::CodeBlock {
                info,
                language,
                fenced,
                closed,
            } => {
                self.u8(4);
                self.opt_text(info.as_deref());
                self.opt_text(language.as_deref());
                self.bool(*fenced);
                self.bool(*closed);
            }
            ContainerProps::FormulaBlock => self.u8(5),
            ContainerProps::Footnote { label } => {
                self.u8(6);
                self.opt_text(label.as_deref());
            }
            ContainerProps::Directive { name } => {
                self.u8(7);
                self.text(name);
            }
            ContainerProps::DefinitionList => self.u8(8),
            ContainerProps::Definition {
                compact,
                body_index,
            } => {
                self.u8(9);
                self.bool(*compact);
                self.u32(*body_index);
            }
            ContainerProps::Paragraph => self.u8(10),
            ContainerProps::Heading { level } => {
                self.u8(11);
                self.u8(*level);
            }
            ContainerProps::TableRow { head, column } => {
                self.u8(12);
                self.bool(*head);
                self.u32(*column);
            }
        }
    }

    fn u8(&mut self, value: u8) {
        self.bytes.push(value);
    }

    fn u32(&mut self, value: u32) {
        self.bytes.extend_from_slice(&value.to_le_bytes());
    }

    fn u64(&mut self, value: u64) {
        self.bytes.extend_from_slice(&value.to_le_bytes());
    }

    fn int(&mut self, value: i64) {
        self.bytes.extend_from_slice(&value.to_le_bytes());
    }

    fn bool(&mut self, value: bool) {
        self.u8(u8::from(value));
    }

    /// A `u32` count.
    fn count(&mut self, count: usize) {
        match u32::try_from(count) {
            Ok(count) => self.u32(count),
            Err(_) => self.over = true,
        }
    }

    fn text(&mut self, value: &str) {
        self.count(value.len());
        self.bytes.extend_from_slice(value.as_bytes());
    }

    fn opt_text(&mut self, value: Option<&str>) {
        self.bool(value.is_some());
        if let Some(value) = value {
            self.text(value);
        }
    }

    fn opt_int(&mut self, value: Option<i64>) {
        self.bool(value.is_some());
        if let Some(value) = value {
            self.int(value);
        }
    }

    /// A byte offset of the source.
    fn offset(&mut self, value: usize) {
        self.count(value);
    }

    /// Byte `bounds` of `text`, in `unit`. An offset that is at no
    /// character fails the message, as one that is too large does.
    fn bounds(&mut self, bounds: Bounds, text: SourceText<'_>, unit: Unit) {
        for at in [bounds.start, bounds.end] {
            self.count(text.to_unit(at, unit).unwrap_or(usize::MAX));
        }
    }

    fn destination(&mut self, dest: &Destination) {
        match dest {
            Destination::Url(url) => {
                self.u8(0);
                self.text(url);
            }
            Destination::Cross { path, anchor } => {
                self.u8(1);
                self.text(path);
                self.opt_text(anchor.as_deref());
            }
            Destination::Reference(label) => {
                self.u8(2);
                self.text(label);
            }
        }
    }

    fn dimensions(&mut self, dimensions: Option<&Dimensions>) {
        self.bool(dimensions.is_some());
        if let Some(dimensions) = dimensions {
            self.int(i64::from(dimensions.width));
            self.opt_int(dimensions.height.map(i64::from));
        }
    }

    fn metadata(&mut self, fields: &Fields) {
        for value in [
            &fields.name,
            &fields.title,
            &fields.subtitle,
            &fields.time,
            &fields.date,
            &fields.authors,
            &fields.keywords,
            &fields.abstract_,
            &fields.state,
            &fields.comment,
        ] {
            self.bool(value.is_some());
            match value {
                None => {}
                Some(Value::Scalar(scalar)) => {
                    self.u8(0);
                    match scalar {
                        Scalar::Null => self.u8(0),
                        Scalar::Bool(value) => {
                            self.u8(1);
                            self.bool(*value);
                        }
                        Scalar::Number(value) => {
                            self.u8(2);
                            self.text(value);
                        }
                        Scalar::Text(value) => {
                            self.u8(3);
                            self.text(value);
                        }
                    }
                }
                Some(Value::List(items)) => {
                    self.u8(1);
                    self.count(items.len());
                    for item in items {
                        match item {
                            Item::Number(value) => {
                                self.u8(0);
                                self.text(value);
                            }
                            Item::Text(value) => {
                                self.u8(1);
                                self.text(value);
                            }
                        }
                    }
                }
            }
        }
    }

    /// A node's record: its kind, its inherited fields, then its own fields
    /// in the contract's order, node-valued fields written as counts.
    fn record(&mut self, node: &Node, id: u64) {
        self.u8(ordinal(&node.kind));
        self.u64(id);
        self.offset(node.span.start);
        self.offset(node.span.end);
        self.opt_text(node.anchor.as_deref());
        self.attributes(&node.attributes);
        match &node.kind {
            Kind::Document { metadata, content } => {
                self.count(content.len());
                self.bool(metadata.is_some());
            }
            Kind::Callout {
                variant,
                collapsed,
                title,
                content,
            } => {
                self.opt_text(variant.as_deref());
                self.bool(collapsed.is_some());
                if let Some(collapsed) = collapsed {
                    self.bool(*collapsed);
                }
                // A present title holds at least one node.
                let title = title.as_deref().filter(|title| !title.is_empty());
                self.bool(title.is_some());
                if let Some(title) = title {
                    self.count(title.len());
                }
                self.count(content.len());
            }
            Kind::Heading { level, content } => {
                self.int(i64::from(*level));
                self.count(content.len());
            }
            Kind::List {
                flavor,
                start,
                delimiter,
                tight,
                items,
            } => {
                self.flavor(*flavor);
                self.opt_int(start.map(|start| i64::try_from(start).unwrap_or(i64::MAX)));
                self.delimiter(*delimiter);
                self.bool(*tight);
                self.count(items.len());
            }
            Kind::ListItem { status, content } => {
                self.status(*status);
                self.count(content.len());
            }
            Kind::CodeBlock {
                info,
                language,
                literal,
                fenced,
                closed,
            } => {
                self.opt_text(info.as_deref());
                self.opt_text(language.as_deref());
                self.text(literal);
                self.bool(*fenced);
                self.bool(*closed);
            }
            Kind::HtmlBlock { literal }
            | Kind::FormulaBlock { literal }
            | Kind::Text { literal }
            | Kind::Code { literal }
            | Kind::Html { literal }
            | Kind::Comment { literal } => self.text(literal),
            Kind::Topic { name } => self.text(name),
            Kind::Formula { mode, literal } => {
                self.u8(match mode {
                    Placement::Embedded => 0,
                    Placement::Standalone => 1,
                });
                self.text(literal);
            }
            Kind::Table {
                columns,
                head,
                content,
            } => {
                self.columns(columns);
                self.count(head.len());
                self.count(content.len());
            }
            Kind::DirectiveBlock {
                name,
                label,
                content,
            } => {
                self.text(name);
                self.bool(label.is_some());
                self.count(content.len());
            }
            Kind::Directive { name, label } => {
                self.text(name);
                self.bool(label.is_some());
            }
            Kind::CrossLink { dest, label } => {
                self.destination(dest);
                self.opt_text(label.as_deref());
            }
            Kind::CrossEmbed {
                dest,
                label,
                dimensions,
            } => {
                self.destination(dest);
                self.opt_text(label.as_deref());
                self.dimensions(dimensions.as_ref());
            }
            Kind::Link {
                dest,
                title,
                content,
            } => {
                self.destination(dest);
                self.opt_text(title.as_deref());
                self.count(content.len());
            }
            Kind::Embed {
                dest,
                title,
                dimensions,
                content,
            } => {
                self.destination(dest);
                self.opt_text(title.as_deref());
                self.dimensions(dimensions.as_ref());
                self.count(content.len());
            }
            Kind::Reference { label, dest, title } => {
                self.text(label);
                self.destination(dest);
                self.opt_text(title.as_deref());
            }
            Kind::Definition {
                term,
                bodies,
                compact,
            } => {
                self.count(term.len());
                self.count(bodies.len());
                for body in bodies {
                    self.count(body.len());
                }
                self.bool(*compact);
            }
            Kind::Citation {
                referent,
                prefix,
                suffix,
            } => {
                match referent {
                    Referent::Bib { key, mode } => {
                        self.u8(0);
                        self.text(key);
                        self.u8(match mode {
                            Mode::Normal => 0,
                            Mode::AuthorInText => 1,
                            Mode::SuppressAuthor => 2,
                        });
                    }
                    // The note is a node-valued field: its record is
                    // before this one.
                    Referent::Footnote(Note::Inline(_)) => {
                        self.u8(1);
                        self.u8(1);
                    }
                    Referent::Footnote(Note::Label(label)) => {
                        self.u8(1);
                        self.u8(0);
                        self.text(label);
                    }
                }
                self.count(prefix.len());
                self.count(suffix.len());
            }
            Kind::Footnote { label, content } => {
                self.opt_text(label.as_deref());
                self.count(content.len());
            }
            Kind::Metadata { fields } => self.metadata(fields),
            Kind::Paragraph { content }
            | Kind::TableCell { content }
            | Kind::DirectiveLabel { content }
            | Kind::Emphasis { content }
            | Kind::Strong { content }
            | Kind::Strikethrough { content }
            | Kind::Mark { content }
            | Kind::Insertion { content }
            | Kind::Span { content }
            | Kind::Superscript { content }
            | Kind::Subscript { content } => self.count(content.len()),
            Kind::TableRow { cells } => self.count(cells.len()),
            Kind::Cite { citations } => self.count(citations.len()),
            Kind::DefinitionList { definitions } => self.count(definitions.len()),
            Kind::ThematicBreak | Kind::SoftBreak | Kind::LineBreak => {}
        }
    }
}
