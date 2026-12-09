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
#[derive(Clone, Debug, PartialEq)]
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

    /// The nodes that this node of a text holds: none for a node that
    /// holds no text.
    pub(crate) fn inner(&self) -> Option<&Vec<Node>> {
        match &self.kind {
            Kind::Emphasis { content }
            | Kind::Strong { content }
            | Kind::Strikethrough { content }
            | Kind::Mark { content }
            | Kind::Insertion { content }
            | Kind::Span { content }
            | Kind::Superscript { content }
            | Kind::Subscript { content }
            | Kind::Link { content, .. }
            | Kind::Embed { content, .. } => Some(content),
            Kind::Cite { citations } => match self.note() {
                Some((_, note)) => match &note.kind {
                    Kind::Footnote { content, .. } => Some(content),
                    _ => None,
                },
                // The text after the last citation of those that the
                // bracket holds so far goes on in it.
                None => citations.last().and_then(Node::last_part),
            },
            _ => None,
        }
    }

    /// The nodes that what this node of a text holds goes on in, where it
    /// is what a piece holds of a node that the pieces before left open:
    /// in the first citation of those of a bracket, which has its prefix
    /// here when it has its key or a prefix here.
    pub(crate) fn lead(&self) -> Option<&Vec<Node>> {
        match &self.kind {
            Kind::Cite { citations } if self.note().is_none() => citations.first()?.lead_part(),
            _ => self.inner(),
        }
    }

    /// The citations of this bracket, to change: none of an inline note,
    /// whose one citation owns its footnote.
    pub(crate) fn cites_mut(&mut self) -> Option<&mut Vec<Node>> {
        if self.note().is_some() {
            return None;
        }
        match &mut self.kind {
            Kind::Cite { citations } => Some(citations),
            _ => None,
        }
    }

    /// Whether this citation has its key: one of a bracket that goes on in
    /// the text of a piece after it could have none so far.
    pub(crate) fn has_key(&self) -> bool {
        matches!(
            &self.kind,
            Kind::Citation {
                referent: Referent::Bib { key, .. },
                ..
            } if !key.is_empty()
        )
    }

    /// The part of this citation that what the pieces before hold of it
    /// goes on in: its prefix when it has its key or a prefix here.
    pub(crate) fn lead_part(&self) -> Option<&Vec<Node>> {
        let before = self.part(false).is_some_and(|prefix| !prefix.is_empty());
        self.part(!(self.has_key() || before))
    }

    /// The part of this citation that the text after what is held of it
    /// goes on in: its suffix when it has its key, or when a piece holds
    /// of it the suffix alone, of a key that a piece before has.
    fn last_part(&self) -> Option<&Vec<Node>> {
        let suffix = self.part(true).is_some_and(|suffix| !suffix.is_empty());
        let prefix = self.part(false).is_some_and(|prefix| !prefix.is_empty());
        self.part(self.has_key() || (suffix && !prefix))
    }

    /// The suffix of this citation (`after`), or its prefix.
    fn part(&self, after: bool) -> Option<&Vec<Node>> {
        match &self.kind {
            Kind::Citation { prefix, suffix, .. } => Some(if after { suffix } else { prefix }),
            _ => None,
        }
    }

    /// That part, to change.
    pub(crate) fn part_mut(&mut self, after: bool) -> Option<&mut Vec<Node>> {
        match &mut self.kind {
            Kind::Citation { prefix, suffix, .. } => Some(if after { suffix } else { prefix }),
            _ => None,
        }
    }

    /// The citation of this inline note, and the footnote that it owns:
    /// none of another node.
    fn note(&self) -> Option<(&Node, &Node)> {
        let Kind::Cite { citations } = &self.kind else {
            return None;
        };
        let [citation] = citations.as_slice() else {
            return None;
        };
        match &citation.kind {
            Kind::Citation {
                referent: Referent::Footnote(Note::Inline(note)),
                ..
            } => Some((citation, note)),
            _ => None,
        }
    }

    /// Where the citation of this inline note is, and the footnote that
    /// it owns, to change.
    fn note_mut(&mut self) -> Option<(&mut Bounds, &mut Node)> {
        let Kind::Cite { citations } = &mut self.kind else {
            return None;
        };
        let [citation] = citations.as_mut_slice() else {
            return None;
        };
        match &mut citation.kind {
            Kind::Citation {
                referent: Referent::Footnote(Note::Inline(note)),
                ..
            } => Some((&mut citation.span, note)),
            _ => None,
        }
    }

    /// The nodes that these lines of a paragraph, a heading or a cell of
    /// a row hold: the text that a cut piece holds a part of.
    pub(crate) fn inner_lines(&self) -> Option<&Vec<Node>> {
        match &self.kind {
            Kind::Paragraph { content }
            | Kind::Heading { content, .. }
            | Kind::TableCell { content } => Some(content),
            _ => None,
        }
    }

    /// Those nodes, to change.
    pub(crate) fn inner_mut(&mut self) -> Option<&mut Vec<Node>> {
        if self.note().is_some() {
            return match &mut self.note_mut()?.1.kind {
                Kind::Footnote { content, .. } => Some(content),
                _ => None,
            };
        }
        match &mut self.kind {
            Kind::Cite { citations } => {
                let last = citations.last_mut()?;
                last.part_mut(last.has_key())
            }
            Kind::Emphasis { content }
            | Kind::Strong { content }
            | Kind::Strikethrough { content }
            | Kind::Mark { content }
            | Kind::Insertion { content }
            | Kind::Span { content }
            | Kind::Superscript { content }
            | Kind::Subscript { content }
            | Kind::Link { content, .. }
            | Kind::Embed { content, .. } => Some(content),
            _ => None,
        }
    }

    /// End this node of a text at `end`, with what it holds its nodes in.
    pub(crate) fn end_at(&mut self, end: usize) {
        self.span.end = end;
        if let Some((citation, note)) = self.note_mut() {
            citation.end = end;
            note.span.end = end;
        }
    }

    /// End this node of a text as `tail` ends, what the text that ends
    /// it holds of it, in a piece that starts at `base`: where it ends,
    /// and the fields that its end tells. `byte` reads the text that the
    /// node is in.
    pub(crate) fn end_as(&mut self, tail: &Node, base: usize, byte: impl Fn(usize) -> Option<u8>) {
        self.span.end = base + tail.span.end;
        if let (Some((citation, note)), Some((theirs, other))) = (self.note_mut(), tail.note()) {
            citation.end = note_end(byte, citation.start, base + theirs.span.end);
            note.span.end = base + other.span.end;
        }
        // The citations were taken one by one (`fuse_cites`).
        self.seal_fields(tail);
    }

    /// Take the fields that the end of this node of a text tells, of
    /// `tail`, which ends as it does: and of a group of citations, those
    /// that its first citation tells the citation that the text before it
    /// goes on in.
    pub(crate) fn seal(&mut self, tail: &Node) {
        self.seal_fields(tail);
        if let (Kind::Cite { citations }, Kind::Cite { citations: theirs }) =
            (&mut self.kind, &tail.kind)
        {
            if let (Some(last), Some(first)) = (citations.last_mut(), theirs.first()) {
                seal_citation(last, first);
            }
        }
    }

    /// Whether this is a bracket of citations whose last citation is of
    /// an author in the text with no key here.
    pub(crate) fn lone_author(&self) -> bool {
        let Kind::Cite { citations } = &self.kind else {
            return false;
        };
        matches!(
            citations.last().map(|citation| &citation.kind),
            Some(Kind::Citation {
                referent: Referent::Bib {
                    key,
                    mode: Mode::AuthorInText,
                },
                ..
            }) if key.is_empty()
        )
    }

    /// Whether this is a bracket of citations that opened past a key: its
    /// first citation is of an author in the text with no key here, which
    /// the text before holds ([`Node::lone_author`] of its first).
    pub(crate) fn past_cite(&self) -> bool {
        let Kind::Cite { citations } = &self.kind else {
            return false;
        };
        matches!(
            citations.first().map(|citation| &citation.kind),
            Some(Kind::Citation {
                referent: Referent::Bib {
                    key,
                    mode: Mode::AuthorInText,
                },
                ..
            }) if key.is_empty()
        )
    }

    /// The innermost bracket of citations that the text of this node ends
    /// in: the deepest down the last nodes, each in the one before (a
    /// note or the suffix of a citation can end in a bracket of its own).
    pub(crate) fn last_cite(&self) -> Option<&Self> {
        let mut at = self.inner_lines()?.last()?;
        let mut found = None;
        loop {
            if matches!(at.kind, Kind::Cite { .. }) {
                found = Some(at);
            }
            let Some(next) = at.inner().and_then(|nodes| nodes.last()) else {
                return found;
            };
            at = next;
        }
    }

    /// Whether this is a bracket of citations whose last citation is of
    /// an author in the text.
    pub(crate) fn of_author(&self) -> bool {
        let Kind::Cite { citations } = &self.kind else {
            return false;
        };
        matches!(
            citations.last().map(|citation| &citation.kind),
            Some(Kind::Citation {
                referent: Referent::Bib {
                    mode: Mode::AuthorInText,
                    ..
                },
                ..
            })
        )
    }

    /// Give the last citation of this bracket the key `key`, of an author
    /// in the text ([`Node::lone_author`]).
    pub(crate) fn lend_key(&mut self, key: String) {
        if let Kind::Cite { citations } = &mut self.kind {
            if let Some(Kind::Citation {
                referent: Referent::Bib { key: own, .. },
                ..
            }) = citations.last_mut().map(|citation| &mut citation.kind)
            {
                *own = key;
            }
        }
    }

    /// Read the citations of this group as those of a bracket: no key in
    /// it is an author in the text.
    pub(crate) fn in_group(&mut self) {
        let Kind::Cite { citations } = &mut self.kind else {
            return;
        };
        for citation in citations {
            if let Kind::Citation {
                referent:
                    Referent::Bib {
                        key,
                        mode: mode @ Mode::AuthorInText,
                    },
                ..
            } = &mut citation.kind
            {
                if !key.is_empty() {
                    *mode = Mode::Normal;
                }
            }
        }
    }

    /// [`Node::seal`] but for the citations of a group.
    fn seal_fields(&mut self, tail: &Node) {
        self.anchor.clone_from(&tail.anchor);
        self.attributes = tail.attributes.clone();
        match (&mut self.kind, &tail.kind) {
            (
                Kind::Link { dest, title, .. },
                Kind::Link {
                    dest: place,
                    title: name,
                    ..
                },
            ) => {
                dest.clone_from(place);
                title.clone_from(name);
            }
            (
                Kind::Embed {
                    dest,
                    title,
                    dimensions,
                    ..
                },
                Kind::Embed {
                    dest: place,
                    title: name,
                    dimensions: sizes,
                    ..
                },
            ) => {
                dest.clone_from(place);
                title.clone_from(name);
                *dimensions = *sizes;
            }
            _ => {}
        }
    }

    /// This node of a text with its fields and none of the nodes it
    /// holds, at `span`: none of a node that holds no nodes. The citation
    /// of a group that it keeps is the one that the text after the node
    /// starts goes on in, its last.
    pub(crate) fn shell(&self, span: Bounds) -> Option<Node> {
        self.shell_of(span, false)
    }

    /// [`Node::shell`] of a node that the text before it is in: the
    /// citation of a group that it keeps is the one that the text before
    /// it ends in, its first.
    pub(crate) fn tail_shell(&self, span: Bounds) -> Option<Node> {
        self.shell_of(span, true)
    }

    fn shell_of(&self, span: Bounds, first: bool) -> Option<Node> {
        let kind = match &self.kind {
            Kind::Emphasis { .. } => Kind::Emphasis { content: vec![] },
            Kind::Strong { .. } => Kind::Strong { content: vec![] },
            Kind::Strikethrough { .. } => Kind::Strikethrough { content: vec![] },
            Kind::Mark { .. } => Kind::Mark { content: vec![] },
            Kind::Insertion { .. } => Kind::Insertion { content: vec![] },
            Kind::Span { .. } => Kind::Span { content: vec![] },
            Kind::Superscript { .. } => Kind::Superscript { content: vec![] },
            Kind::Subscript { .. } => Kind::Subscript { content: vec![] },
            Kind::Link { dest, title, .. } => Kind::Link {
                dest: dest.clone(),
                title: title.clone(),
                content: vec![],
            },
            Kind::Embed {
                dest,
                title,
                dimensions,
                ..
            } => Kind::Embed {
                dest: dest.clone(),
                title: title.clone(),
                dimensions: *dimensions,
                content: vec![],
            },
            Kind::Cite { citations } if self.note().is_none() => {
                // The citation that the text goes on in.
                let citation = if first {
                    citations.first()
                } else {
                    citations.last()
                };
                let Kind::Citation { referent, .. } = &citation?.kind else {
                    return None;
                };
                let referent = match referent {
                    Referent::Bib { key, mode } => Referent::Bib {
                        key: key.clone(),
                        mode: *mode,
                    },
                    Referent::Footnote(Note::Label(label)) => {
                        Referent::Footnote(Note::Label(label.clone()))
                    }
                    Referent::Footnote(Note::Inline(_)) => return None,
                };
                let citation = Kind::Citation {
                    referent,
                    prefix: vec![],
                    suffix: vec![],
                };
                Kind::Cite {
                    citations: vec![Node::new(citation, span)],
                }
            }
            Kind::Cite { .. } => {
                let note = Kind::Footnote {
                    label: None,
                    content: vec![],
                };
                let citation = Kind::Citation {
                    referent: Referent::Footnote(Note::Inline(Box::new(Node::new(note, span)))),
                    prefix: vec![],
                    suffix: vec![],
                };
                Kind::Cite {
                    citations: vec![Node::new(citation, span)],
                }
            }
            _ => return None,
        };
        let mut node = Node::new(kind, span);
        node.anchor.clone_from(&self.anchor);
        node.attributes = self.attributes.clone();
        Some(node)
    }

    /// The nodes this node owns, mutably, in canonical walk order.
    pub fn owned_mut(&mut self) -> Vec<&mut Node> {
        let mut list: Vec<&mut Node> = vec![];
        self.kind.each_mut(|node| list.push(node));
        list
    }

    /// Whether the nodes of `one` are those of `other`, each with what it
    /// owns. The nodes are taken apart: each pair is told by what the two
    /// are with a thematic break for each node they own, and the nodes they
    /// own are told after them, from a list on the heap.
    pub(crate) fn alike(one: Vec<Node>, other: Vec<Node>) -> bool {
        if one.len() != other.len() {
            return false;
        }
        let mut left: Vec<(Node, Node)> = one.into_iter().zip(other).collect();
        while let Some((mut here, mut there)) = left.pop() {
            let (own, their) = (here.strip(), there.strip());
            if here != there || own.len() != their.len() {
                return false;
            }
            left.extend(own.into_iter().zip(their));
        }
        true
    }

    /// Take the nodes this node owns, leaving a thematic break for each.
    fn strip(&mut self) -> Vec<Node> {
        let mut list = vec![];
        self.kind.each_mut(|child| {
            let bare = Node::new(Kind::ThematicBreak, Bounds::new(0, 0));
            list.push(core::mem::replace(child, bare));
        });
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
    /// Take `more`, the raw text of the next share of a node of this kind
    /// that a cut between reads parts (a code span, a formula, a comment,
    /// HTML), into this one. `whole` tells that `more` is its last share:
    /// a code span or a formula then takes the padding off its ends, as one
    /// read whole does. False, and nothing taken, where `more` is of
    /// another kind or this is no raw text.
    pub fn fuse_raw(&mut self, more: &Kind, whole: bool) -> bool {
        match (self, more) {
            (Kind::Code { literal: value }, Kind::Code { literal: more }) => {
                value.push_str(more);
                if whole {
                    code_whole(value);
                }
            }
            (Kind::Comment { literal: value }, Kind::Comment { literal: more })
            | (Kind::Html { literal: value }, Kind::Html { literal: more }) => {
                value.push_str(more);
            }
            (Kind::Formula { literal: value, .. }, Kind::Formula { literal: more, .. }) => {
                value.push_str(more);
                if whole {
                    formula_whole(value);
                }
            }
            _ => return false,
        }
        true
    }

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

/// Where the text of an inline note ends, which is from `start` to the
/// `]` at `end`: a last line of only its prefix, before the `]`, is not
/// the note's, which ends with the line ending then. `byte` reads the
/// text that the note is in.
pub(crate) fn note_end(byte: impl Fn(usize) -> Option<u8>, start: usize, end: usize) -> usize {
    let mut at = end;
    while at > start && matches!(byte(at - 1), Some(b' ' | b'\t' | b'>')) {
        at -= 1;
    }
    if at < end && at > start && matches!(byte(at - 1), Some(b'\n' | b'\r')) {
        at
    } else {
        end
    }
}

/// Take what the citation `first` that ends a group tells into `last`,
/// the one of it that the text before goes on in, as the read of the
/// whole group does (`fuse_cites`): the call of a footnote is its label
/// whole, and a citation with no key so far has the key that ends it, no
/// author in the text where the group goes on.
fn seal_citation(last: &mut Node, first: &Node) {
    let had = last.has_key();
    match (&mut last.kind, &first.kind) {
        (
            Kind::Citation {
                referent: Referent::Footnote(Note::Label(label)),
                ..
            },
            Kind::Citation {
                referent: Referent::Footnote(Note::Label(told)),
                ..
            },
        ) => label.clone_from(told),
        (
            Kind::Citation { referent, .. },
            Kind::Citation {
                referent: Referent::Bib { key, mode },
                ..
            },
        ) if !had && !key.is_empty() => {
            *referent = Referent::Bib {
                key: key.clone(),
                mode: match mode {
                    Mode::AuthorInText => Mode::Normal,
                    other => *other,
                },
            };
        }
        _ => {}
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
