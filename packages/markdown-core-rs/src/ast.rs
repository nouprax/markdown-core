//! The canonical AST (`docs/specs/canonical-ast.json`).
//!
//! Every node kind is one variant of [`Kind`], carrying exactly the fields
//! the contract gives that kind, so a consumer that matches on [`Kind`]
//! handles every kind or does not compile.
//! A node's source is its [`Node::span`]: a byte range of the document
//! source.

/// A node's range of the UTF-8 source, in bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Bounds {
    pub start: usize,
    pub end: usize,
}

impl Bounds {
    pub fn new(start: usize, end: usize) -> Bounds {
        debug_assert!(start <= end, "expected a forward span");
        Bounds { start, end }
    }
}

/// One canonical AST node.
#[derive(Debug, PartialEq)]
pub struct Node {
    /// The node's range of the source.
    pub span: Bounds,
    pub anchor: Option<String>,
    pub attributes: Attributes,
    pub kind: Kind,
}

/// A tree drops without recursion, whatever its depth: a node moves the
/// kind of each node it owns that owns nodes onto a list on the heap,
/// leaving a thematic break, which owns none, and each kind taken off the
/// list does the same before it drops.
impl Drop for Node {
    fn drop(&mut self) {
        let mut left: Vec<Kind> = vec![];
        self.kind.each_mut(|child| child.shed(&mut left));
        while let Some(mut kind) = left.pop() {
            kind.each_mut(|child| child.shed(&mut left));
        }
    }
}

std::thread_local! {
    /// Whether a clone in progress copies one level only.
    static SHALLOW: core::cell::Cell<bool> = const { core::cell::Cell::new(false) };
}

/// A tree clones without recursion, whatever its depth: each node is first
/// copied one level deep (the nodes it owns copied as thematic breaks),
/// then each owned copy takes the kind of its original the same way.
impl Clone for Node {
    fn clone(&self) -> Node {
        struct Reset;
        impl Drop for Reset {
            fn drop(&mut self) {
                SHALLOW.with(|flag| flag.set(false));
            }
        }
        let shallow = || Node {
            span: self.span,
            anchor: self.anchor.clone(),
            attributes: self.attributes.clone(),
            kind: Kind::ThematicBreak,
        };
        if SHALLOW.with(core::cell::Cell::get) {
            return shallow();
        }
        SHALLOW.with(|flag| flag.set(true));
        let _reset = Reset;
        let mut root = shallow();
        let mut stack: Vec<(&Node, &mut Node)> = vec![(self, &mut root)];
        while let Some((from, to)) = stack.pop() {
            to.kind = from.kind.clone();
            let sources = from.owned();
            let copies = Node::owned_mut(to);
            debug_assert_eq!(sources.len(), copies.len());
            stack.extend(sources.into_iter().zip(copies));
        }
        root
    }
}

impl Node {
    pub fn new(kind: Kind, span: Bounds) -> Node {
        Node {
            span,
            anchor: None,
            attributes: Attributes::default(),
            kind,
        }
    }

    /// Where the node's source starts.
    pub fn start(&self) -> usize {
        self.span.start
    }

    /// Where the node's source ends.
    pub fn end(&self) -> usize {
        self.span.end
    }

    /// The nodes this node owns, in canonical walk order.
    pub fn owned(&self) -> Vec<&Node> {
        let mut list: Vec<&Node> = vec![];
        match &self.kind {
            Kind::Document { metadata, content } => {
                list.extend(metadata.iter().map(|node| &**node));
                list.extend(content);
            }
            Kind::Callout { title, content, .. } => {
                list.extend(title.iter().flatten());
                list.extend(content);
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
            | Kind::Footnote { content, .. } => list.extend(content),
            Kind::List { items, .. } => list.extend(items),
            Kind::Table { head, content, .. } => {
                list.extend(head);
                list.extend(content);
            }
            Kind::TableRow { cells } => list.extend(cells),
            Kind::DirectiveBlock { label, content, .. } => {
                list.extend(label.iter().map(|node| &**node));
                list.extend(content);
            }
            Kind::Directive { label, .. } => list.extend(label.iter().map(|node| &**node)),
            Kind::Cite { citations } => list.extend(citations),
            Kind::DefinitionList { definitions } => list.extend(definitions),
            Kind::Definition { term, bodies, .. } => {
                list.extend(term);
                list.extend(bodies.iter().flatten());
            }
            Kind::Citation {
                referent,
                prefix,
                suffix,
            } => {
                if let Referent::Footnote(Note::Inline(note)) = referent {
                    list.push(note);
                }
                list.extend(prefix);
                list.extend(suffix);
            }
            Kind::ThematicBreak
            | Kind::CodeBlock { .. }
            | Kind::HtmlBlock { .. }
            | Kind::FormulaBlock { .. }
            | Kind::Text { .. }
            | Kind::SoftBreak
            | Kind::LineBreak
            | Kind::Code { .. }
            | Kind::Html { .. }
            | Kind::CrossLink { .. }
            | Kind::CrossEmbed { .. }
            | Kind::Comment { .. }
            | Kind::Formula { .. }
            | Kind::Topic { .. }
            | Kind::Metadata { .. }
            | Kind::Reference { .. } => {}
        }
        list
    }

    /// The nodes this node owns, mutably, in canonical walk order.
    pub fn owned_mut(&mut self) -> Vec<&mut Node> {
        let mut list: Vec<&mut Node> = vec![];
        self.kind.each_mut(|node| list.push(node));
        list
    }

    /// Move the node's kind onto `left` when it owns nodes, leaving a
    /// thematic break.
    fn shed(&mut self, left: &mut Vec<Kind>) {
        let mut bare = true;
        self.kind.each_mut(|_| bare = false);
        if !bare {
            left.push(core::mem::replace(&mut self.kind, Kind::ThematicBreak));
        }
    }
}

impl Kind {
    /// Call `visit` on each node this node owns, in canonical walk order.
    fn each_mut<'a>(&'a mut self, mut visit: impl FnMut(&'a mut Node)) {
        match self {
            Kind::Document { metadata, content } => {
                if let Some(node) = metadata {
                    visit(node);
                }
                content.iter_mut().for_each(visit);
            }
            Kind::Callout { title, content, .. } => {
                title.iter_mut().flatten().for_each(&mut visit);
                content.iter_mut().for_each(visit);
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
            | Kind::Footnote { content, .. }
            | Kind::List { items: content, .. }
            | Kind::TableRow { cells: content }
            | Kind::Cite { citations: content }
            | Kind::DefinitionList {
                definitions: content,
            } => content.iter_mut().for_each(visit),
            Kind::Table { head, content, .. } => {
                head.iter_mut().for_each(&mut visit);
                content.iter_mut().for_each(visit);
            }
            Kind::DirectiveBlock { label, content, .. } => {
                if let Some(node) = label {
                    visit(node);
                }
                content.iter_mut().for_each(visit);
            }
            Kind::Directive { label, .. } => {
                if let Some(node) = label {
                    visit(node);
                }
            }
            Kind::Definition { term, bodies, .. } => {
                term.iter_mut().for_each(&mut visit);
                bodies.iter_mut().flatten().for_each(visit);
            }
            Kind::Citation {
                referent,
                prefix,
                suffix,
            } => {
                if let Referent::Footnote(Note::Inline(note)) = referent {
                    visit(note);
                }
                prefix.iter_mut().for_each(&mut visit);
                suffix.iter_mut().for_each(visit);
            }
            Kind::ThematicBreak
            | Kind::CodeBlock { .. }
            | Kind::HtmlBlock { .. }
            | Kind::FormulaBlock { .. }
            | Kind::Text { .. }
            | Kind::SoftBreak
            | Kind::LineBreak
            | Kind::Code { .. }
            | Kind::Html { .. }
            | Kind::CrossLink { .. }
            | Kind::CrossEmbed { .. }
            | Kind::Comment { .. }
            | Kind::Formula { .. }
            | Kind::Topic { .. }
            | Kind::Metadata { .. }
            | Kind::Reference { .. } => {}
        }
    }
}

/// Universal attributes: classes, then records, both in source order.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Attributes {
    pub classes: Vec<String>,
    pub records: Vec<Record>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Record {
    pub name: String,
    pub value: String,
}

/// Every node kind and its fields, in contract order.
#[derive(Clone, Debug, PartialEq)]
pub enum Kind {
    Document {
        metadata: Option<Box<Node>>,
        content: Vec<Node>,
    },
    Callout {
        variant: Option<String>,
        collapsed: Option<bool>,
        title: Option<Vec<Node>>,
        content: Vec<Node>,
    },
    Paragraph {
        content: Vec<Node>,
    },
    Heading {
        level: u8,
        content: Vec<Node>,
    },
    ThematicBreak,
    List {
        flavor: Flavor,
        start: Option<u64>,
        delimiter: Option<Delimiter>,
        tight: bool,
        items: Vec<Node>,
    },
    ListItem {
        status: Option<Status>,
        content: Vec<Node>,
    },
    CodeBlock {
        info: Option<String>,
        language: Option<String>,
        literal: String,
        fenced: bool,
        closed: bool,
    },
    HtmlBlock {
        literal: String,
    },
    FormulaBlock {
        literal: String,
    },
    Table {
        columns: Vec<Flow>,
        head: Vec<Node>,
        content: Vec<Node>,
    },
    TableRow {
        cells: Vec<Node>,
    },
    TableCell {
        content: Vec<Node>,
    },
    DirectiveBlock {
        name: String,
        label: Option<Box<Node>>,
        content: Vec<Node>,
    },
    DirectiveLabel {
        content: Vec<Node>,
    },
    Text {
        literal: String,
    },
    SoftBreak,
    LineBreak,
    Code {
        literal: String,
    },
    Html {
        literal: String,
    },
    CrossLink {
        dest: Destination,
        label: Option<String>,
    },
    CrossEmbed {
        dest: Destination,
        label: Option<String>,
        dimensions: Option<Dimensions>,
    },
    Comment {
        literal: String,
    },
    Formula {
        mode: Placement,
        literal: String,
    },
    Emphasis {
        content: Vec<Node>,
    },
    Strong {
        content: Vec<Node>,
    },
    Strikethrough {
        content: Vec<Node>,
    },
    Mark {
        content: Vec<Node>,
    },
    Insertion {
        content: Vec<Node>,
    },
    Span {
        content: Vec<Node>,
    },
    Superscript {
        content: Vec<Node>,
    },
    Subscript {
        content: Vec<Node>,
    },
    Link {
        dest: Destination,
        title: Option<String>,
        content: Vec<Node>,
    },
    Embed {
        dest: Destination,
        title: Option<String>,
        dimensions: Option<Dimensions>,
        content: Vec<Node>,
    },
    Directive {
        name: String,
        label: Option<Box<Node>>,
    },
    Cite {
        citations: Vec<Node>,
    },
    Topic {
        name: String,
    },
    DefinitionList {
        definitions: Vec<Node>,
    },
    Definition {
        term: Vec<Node>,
        bodies: Vec<Vec<Node>>,
        compact: bool,
    },
    Citation {
        referent: Referent,
        prefix: Vec<Node>,
        suffix: Vec<Node>,
    },
    Footnote {
        label: Option<String>,
        content: Vec<Node>,
    },
    Metadata {
        fields: Box<Fields>,
    },
    Reference {
        label: String,
        dest: Destination,
        title: Option<String>,
    },
}

/// The status a list item's task check gives it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    /// `[ ]`.
    Open,
    /// `[x]` or `[X]`.
    Done,
    /// `[?]`.
    Question,
    /// `[-]`.
    Cancelled,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Flavor {
    Bullet,
    Ordered,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Delimiter {
    Period,
    Parenthesis,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Flow {
    None,
    Left,
    Center,
    Right,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Placement {
    Embedded,
    Standalone,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Normal,
    AuthorInText,
    SuppressAuthor,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Destination {
    Url(String),
    Cross {
        path: String,
        anchor: Option<String>,
    },
    Reference(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Dimensions {
    pub width: u32,
    pub height: Option<u32>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Referent {
    Bib { key: String, mode: Mode },
    Footnote(Note),
}

/// The footnote a footnote referent names.
#[derive(Clone, Debug, PartialEq)]
pub enum Note {
    Label(String),
    /// An inline note owns its footnote.
    Inline(Box<Node>),
}

/// The ten metadata fields, in contract order.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Fields {
    pub name: Option<Value>,
    pub title: Option<Value>,
    pub subtitle: Option<Value>,
    pub time: Option<Value>,
    pub date: Option<Value>,
    pub authors: Option<Value>,
    pub keywords: Option<Value>,
    pub abstract_: Option<Value>,
    pub state: Option<Value>,
    pub comment: Option<Value>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Value {
    Scalar(Scalar),
    List(Vec<Item>),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Scalar {
    Null,
    Bool(bool),
    Number(String),
    Text(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Item {
    Number(String),
    Text(String),
}
