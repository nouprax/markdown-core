//! One read of a part of a tile, turned into everything the server shows of
//! it (`docs/architecture/language-server.md` §3.4).
//!
//! Every offset in [`Facts`] is relative to the start of its part, so a part
//! that moves keeps its facts as they are.

use markdown_core::ast::{Bounds, Destination, Kind, Node};
use markdown_core::session::{Class, MarkRole, MarkState, NodeHead, TileNodes, Token, TokenOwner};
use std::collections::{BTreeSet, HashMap};

/// The semantic token types, in legend order.
pub const TOKEN_TYPES: &[&str] = &[
    "heading",
    "emphasis",
    "strong",
    "strikethrough",
    "mark",
    "insertion",
    "superscript",
    "subscript",
    "span",
    "link",
    "image",
    "code",
    "formula",
    "comment",
    "html",
    "quote",
    "list",
    "table",
    "reference",
    "footnote",
    "citation",
    "metadata",
    "directive",
    "definition",
    "topic",
    "break",
    "text",
];

/// The semantic token modifiers, in legend order: bit `i` is entry `i`.
pub const TOKEN_MODIFIERS: &[&str] = &[
    "delimiter",
    "prefix",
    "literal",
    "unclosed",
    "unmatched",
    "unresolved",
    "heading",
    "emphasis",
    "strong",
    "strikethrough",
    "link",
];

/// What a node or container is to a reader: an index of [`TOKEN_TYPES`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Category(pub u32);

impl Category {
    pub const HEADING: Self = Self(0);
    pub const EMPHASIS: Self = Self(1);
    pub const STRONG: Self = Self(2);
    pub const STRIKETHROUGH: Self = Self(3);
    pub const LINK: Self = Self(9);
    pub const TEXT: Self = Self(26);

    /// The category of `kind`, or none for a node that adds no style of its
    /// own (the document, a paragraph, text, breaks).
    pub fn of(kind: &Kind) -> Option<Self> {
        let index = match kind {
            Kind::Heading { .. } => 0,
            Kind::Emphasis { .. } => 1,
            Kind::Strong { .. } => 2,
            Kind::Strikethrough { .. } => 3,
            Kind::Mark { .. } => 4,
            Kind::Insertion { .. } => 5,
            Kind::Superscript { .. } => 6,
            Kind::Subscript { .. } => 7,
            Kind::Span { .. } => 8,
            Kind::Link { .. } | Kind::CrossLink { .. } => 9,
            Kind::Embed { .. } | Kind::CrossEmbed { .. } => 10,
            Kind::Code { .. } | Kind::CodeBlock { .. } => 11,
            Kind::Formula { .. } | Kind::FormulaBlock { .. } => 12,
            Kind::Comment { .. } => 13,
            Kind::Html { .. } | Kind::HtmlBlock { .. } => 14,
            Kind::Callout { .. } => 15,
            Kind::List { .. } | Kind::ListItem { .. } => 16,
            Kind::Table { .. } | Kind::TableRow { .. } | Kind::TableCell { .. } => 17,
            Kind::Reference { .. } => 18,
            Kind::Footnote { .. } => 19,
            Kind::Cite { .. } | Kind::Citation { .. } => 20,
            Kind::Metadata { .. } => 21,
            Kind::Directive { .. } | Kind::DirectiveBlock { .. } | Kind::DirectiveLabel { .. } => {
                22
            }
            Kind::DefinitionList { .. } | Kind::Definition { .. } => 23,
            Kind::Topic { .. } => 24,
            Kind::ThematicBreak => 25,
            Kind::Document { .. }
            | Kind::Paragraph { .. }
            | Kind::Text { .. }
            | Kind::SoftBreak
            | Kind::LineBreak => return None,
        };
        Some(Self(index))
    }

    /// The modifier bit that an outer node of this category gives the
    /// tokens inside it, if it gives one.
    fn style(self) -> u32 {
        match self {
            Self::HEADING => modifier::HEADING,
            Self::EMPHASIS => modifier::EMPHASIS,
            Self::STRONG => modifier::STRONG,
            Self::STRIKETHROUGH => modifier::STRIKETHROUGH,
            Self::LINK => modifier::LINK,
            _ => 0,
        }
    }
}

/// Bits of [`TOKEN_MODIFIERS`].
pub mod modifier {
    pub const DELIMITER: u32 = 1 << 0;
    pub const PREFIX: u32 = 1 << 1;
    pub const LITERAL: u32 = 1 << 2;
    pub const UNCLOSED: u32 = 1 << 3;
    pub const UNMATCHED: u32 = 1 << 4;
    pub const UNRESOLVED: u32 = 1 << 5;
    pub const HEADING: u32 = 1 << 6;
    pub const EMPHASIS: u32 = 1 << 7;
    pub const STRONG: u32 = 1 << 8;
    pub const STRIKETHROUGH: u32 = 1 << 9;
    pub const LINK: u32 = 1 << 10;
}

/// One semantic token: bytes of the part, a type and modifiers.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SemanticToken {
    pub start: usize,
    pub end: usize,
    pub category: Category,
    pub modifiers: u32,
}

/// Why a range is reported as a diagnostic.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FlagCode {
    /// A full or collapsed reference whose label nothing defines.
    UnresolvedReference,
    /// A fenced block that no fence closes.
    UnclosedFence,
    /// A delimiter that could open and whose host ended first.
    UnclosedDelimiter,
    /// A delimiter that found nothing to pair with.
    UnmatchedDelimiter,
}

impl FlagCode {
    pub fn code(self) -> &'static str {
        match self {
            Self::UnresolvedReference => "unresolved-reference",
            Self::UnclosedFence => "unclosed-fence",
            Self::UnclosedDelimiter => "unclosed-delimiter",
            Self::UnmatchedDelimiter => "unmatched-delimiter",
        }
    }
}

/// A diagnostic of a part.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Flag {
    pub start: usize,
    pub end: usize,
    pub code: FlagCode,
}

/// A heading, or the share of one that a part holds.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct HeadingFact {
    pub level: u8,
    pub start: usize,
    pub end: usize,
    /// The text it shows (the literals of its inline nodes), in this part.
    pub text: String,
    /// This part goes on with a heading that an earlier part of the tile
    /// opened.
    pub continued: bool,
}

/// A link or an embed with a URL, or with the label of a definition.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LinkFact {
    pub start: usize,
    pub end: usize,
    /// The part holds the rest of a link that an earlier part starts: the
    /// link is longer than a part, and the two are one ([`whole`]).
    pub continued: bool,
    pub destination: Destination,
    pub title: Option<String>,
}

/// A reference link (full, collapsed or shortcut) and its label.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LabelFact {
    /// The whole link, from its first bracket to its last, or the share of
    /// it in this part.
    pub start: usize,
    pub end: usize,
    pub label: String,
    /// As [`LinkFact::continued`].
    pub continued: bool,
}

/// What a link fact is, to tell the shares of one link from two links.
pub trait Share {
    fn bounds(&self) -> (usize, usize);
    fn continued(&self) -> bool;
    /// The share `other`, which follows this one, is of the same link.
    fn same(&self, other: &Self) -> bool;
}

impl Share for LinkFact {
    fn bounds(&self) -> (usize, usize) {
        (self.start, self.end)
    }
    fn continued(&self) -> bool {
        self.continued
    }
    fn same(&self, other: &Self) -> bool {
        self.destination == other.destination
    }
}

impl Share for LabelFact {
    fn bounds(&self) -> (usize, usize) {
        (self.start, self.end)
    }
    fn continued(&self) -> bool {
        self.continued
    }
    fn same(&self, other: &Self) -> bool {
        self.label == other.label
    }
}

/// The links of `shares` (in source order, each with the absolute start of
/// its part) as wholes, in absolute bytes: a share that continues a link
/// joins the share before it that ends where it starts and names the same
/// target. A link longer than a part is read as a share in each part.
pub fn whole<T: Share>(shares: Vec<(usize, &T)>) -> Vec<(Bounds, &T)> {
    let mut out: Vec<(Bounds, &T)> = Vec::with_capacity(shares.len());
    // The links that end at a byte, outermost first: the shares a part
    // holds come outer before inner, and so do the shares that go on in the
    // next part, so the first continuation joins the outermost link.
    let mut ending: HashMap<usize, Vec<usize>> = HashMap::new();
    for (base, share) in shares {
        let (start, end) = share.bounds();
        let bounds = Bounds::new(base + start, base + end);
        if share.continued() {
            let earlier = ending.get_mut(&bounds.start).and_then(|open| {
                let at = open.iter().position(|&at| out[at].1.same(share))?;
                Some(open.remove(at))
            });
            if let Some(at) = earlier {
                out[at].0.end = bounds.end;
                ending.entry(bounds.end).or_default().push(at);
                continue;
            }
        }
        ending.entry(bounds.end).or_default().push(out.len());
        out.push((bounds, share));
    }
    out
}

/// A link reference definition.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DefinitionFact {
    pub start: usize,
    pub end: usize,
    pub label: String,
    pub destination: String,
    pub title: Option<String>,
}

/// Everything the server shows of one part.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Facts {
    pub tokens: Vec<SemanticToken>,
    pub flags: Vec<Flag>,
    pub headings: Vec<HeadingFact>,
    pub links: Vec<LinkFact>,
    pub labels: Vec<LabelFact>,
    pub definitions: Vec<DefinitionFact>,
    /// Depths in `TileNodes::path` of the containers this part opens that
    /// may fold.
    pub opens: Vec<u16>,
    /// The `Unresolved` brackets of the part. A full or collapsed reference
    /// may span parts, so the brackets of a tile are paired when a request
    /// comes ([`references`]), not per part.
    pub brackets: Vec<Bracket>,
    /// Where each link (not an embed) that starts in the part starts. Link
    /// text holds no link, so brackets around one open no reference.
    pub links_from: Vec<usize>,
}

/// An `Unresolved` bracket delimiter: its bytes in its part, and its side.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Bracket {
    pub start: usize,
    pub end: usize,
    pub open: bool,
}

/// A full (`[text][label]`) or collapsed (`[label][]`) reference that no
/// definition resolves, in the bytes its brackets were given in.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Reference {
    /// From its first bracket to its last.
    pub whole: Bounds,
    /// The label, between its brackets.
    pub label: Bounds,
}

/// The unresolved references that `brackets` (the `Unresolved` brackets of
/// one tile, in source order, in absolute bytes) form. Brackets of a
/// tile nest, so a stack pairs them; a pair followed at once by another is a
/// reference, labelled by the second pair or, when that is empty, by the
/// first, when `definable` says that label could be defined and the text
/// of the first pair holds no link (`links_from`, absolute, or a reference
/// formed inside it first) unless `image` says its bracket opens an image; a second pair that opens an image is
/// no label. A pair whose
/// label could not is left free to open a reference of its own
/// (`[a][b[c]][d]` is the reference `[b[c]][d]`).
pub fn references(
    brackets: impl IntoIterator<Item = Bracket>,
    links_from: &[usize],
    image: impl Fn(usize) -> bool,
    definable: impl Fn(Bounds) -> bool,
) -> Vec<Reference> {
    let mut open = Vec::new();
    let mut pairs: Vec<(Bounds, Bounds)> = Vec::new();
    for bracket in brackets {
        let bounds = Bounds::new(bracket.start, bracket.end);
        if bracket.open {
            open.push(bounds);
        } else if let Some(first) = open.pop() {
            pairs.push((first, bounds));
        }
    }
    pairs.sort_unstable_by_key(|(first, _)| first.start);
    let mut out = Vec::new();
    let mut used = vec![false; pairs.len()];
    // A pair is read when its closing bracket is met, so an inner reference
    // is formed before the pair around it, and the links it forms count as
    // links in that pair's text.
    let mut order: Vec<usize> = (0..pairs.len()).collect();
    order.sort_unstable_by_key(|&at| pairs[at].1.start);
    let mut formed = BTreeSet::new();
    for at in order {
        if used[at] {
            continue;
        }
        let (first, close) = pairs[at];
        let opens_image = image(first.start);
        // Text that holds a link is no link text (`links_from` is sorted);
        // the description of an image may hold one.
        let after = links_from.partition_point(|&from| from < first.end);
        let holds_link = links_from
            .get(after)
            .is_some_and(|&from| from < close.start)
            || formed.range(first.end..close.start).next().is_some();
        if holds_link && !opens_image {
            continue;
        }
        // Openers are sorted and start apart: the one right after `close`
        // is found by its start.
        let Ok(next) = pairs.binary_search_by_key(&close.end, |(second, _)| second.start) else {
            continue;
        };
        let (second, last) = pairs[next];
        // `![` opens an image, never the label of a reference.
        if image(second.start) {
            continue;
        }
        let inner = Bounds::new(second.end, last.start);
        let label = if inner.start == inner.end {
            Bounds::new(first.end, close.start)
        } else {
            inner
        };
        if !definable(label) {
            continue;
        }
        used[next] = true;
        if !opens_image {
            formed.insert(first.start);
        }
        out.push(Reference {
            whole: Bounds::new(first.start, last.end),
            label,
        });
    }
    out.sort_unstable_by_key(|reference| reference.whole.start);
    out
}

/// What a node or a container gives the tokens it owns.
#[derive(Clone, Copy, Debug)]
struct Frame {
    category: Option<Category>,
    outer: u32,
    heading: Option<usize>,
}

impl Frame {
    const ROOT: Self = Self {
        category: None,
        outer: 0,
        heading: None,
    };

    fn inner(self, kind: &Kind) -> Self {
        match Category::of(kind) {
            Some(category) => Self {
                category: Some(category),
                outer: self.outer | self.category.map_or(0, Category::style),
                heading: self.heading,
            },
            None => self,
        }
    }
}

/// Whether a block of `kind` is closed by a fence that can be missing.
fn fenced(kind: &Kind) -> bool {
    matches!(
        kind,
        Kind::CodeBlock { fenced: true, .. }
            | Kind::FormulaBlock { .. }
            | Kind::DirectiveBlock { .. }
    )
}

/// Whether a container of `kind` folds when it opens in a part.
fn folds(kind: &Kind) -> bool {
    !matches!(
        kind,
        Kind::Paragraph { .. }
            | Kind::Heading { .. }
            | Kind::TableRow { .. }
            | Kind::TableCell { .. }
            | Kind::DirectiveLabel { .. }
    )
}

/// The bytes of a part of `snapshot` that a read gave: the part's
/// `(TileNodes, tokens)`.
pub fn derive(nodes: &TileNodes, tokens: &[Token]) -> Facts {
    let base = nodes.bounds.start;
    let rel = |bounds: Bounds| (bounds.start - base, bounds.end - base);
    let mut facts = Facts::default();

    // Frames of the containers of the path, outermost first.
    let mut heads = Vec::with_capacity(nodes.path.len());
    let mut frame = Frame::ROOT;
    let mut open_fences = Vec::new();
    for (depth, head) in nodes.path.iter().enumerate() {
        frame = head_frame(frame, head, nodes.bounds, base, &mut facts);
        heads.push(frame);
        let depth = u16::try_from(depth).expect("a path deeper than u16");
        if head.opener.is_some() {
            if folds(&head.shell.kind) {
                facts.opens.push(depth);
            }
            if fenced(&head.shell.kind) && !head.closed {
                open_fences.push(TokenOwner::Container(depth));
            }
        }
    }

    // Frames of the nodes, by pre-order ordinal.
    let mut frames: Vec<Frame> = Vec::new();
    let mut stack: Vec<(&Node, Frame)> = nodes.nodes.iter().rev().map(|n| (n, frame)).collect();
    while let Some((node, outer)) = stack.pop() {
        let ordinal = u32::try_from(frames.len()).expect("more nodes than u32");
        let mut own = outer.inner(&node.kind);
        let (start, end) = rel(node.span);
        // A link starts with its opening bracket; a share of one that starts
        // with anything else goes on from a part before.
        // Only links ask, and tokens are in source order: a binary search,
        // not a scan for each node.
        let linked = matches!(
            node.kind,
            Kind::Link { .. } | Kind::Embed { .. } | Kind::CrossLink { .. }
        );
        let opens = linked
            && tokens
                .get(tokens.partition_point(|token| token.bounds.start < node.span.start))
                .is_some_and(|token| {
                    token.bounds.start == node.span.start
                        && matches!(token.class, Class::Delimiter(mark) if mark.role == MarkRole::Open)
                });
        if opens && matches!(node.kind, Kind::Link { .. } | Kind::CrossLink { .. }) {
            facts.links_from.push(start);
        }
        match &node.kind {
            Kind::Heading { level, .. } => {
                own.heading = Some(facts.headings.len());
                facts.headings.push(HeadingFact {
                    level: *level,
                    start,
                    end,
                    text: String::new(),
                    continued: false,
                });
            }
            Kind::Link { dest, title, .. } | Kind::Embed { dest, title, .. }
                if !matches!(dest, Destination::Cross { .. }) =>
            {
                let continued = node.span.start == base && !opens;
                if let Destination::Reference(label) = dest {
                    facts.labels.push(LabelFact {
                        start,
                        end,
                        label: label.clone(),
                        continued,
                    });
                }
                facts.links.push(LinkFact {
                    start,
                    end,
                    continued,
                    destination: dest.clone(),
                    title: title.clone(),
                });
            }
            Kind::Reference { label, dest, title } => facts.definitions.push(DefinitionFact {
                start,
                end,
                label: label.clone(),
                destination: destination_text(dest),
                title: title.clone(),
            }),
            // The text a heading shows is the text of its inline nodes, as
            // the parser read it: escapes and entities resolved, and no
            // destination, title or label of a link.
            Kind::Text { literal } | Kind::Code { literal } | Kind::Formula { literal, .. } => {
                if let Some(index) = own.heading {
                    facts.headings[index].text.push_str(literal);
                }
            }
            // A cross link is a leaf: it shows its label, or else its
            // target.
            Kind::CrossLink { dest, label } | Kind::CrossEmbed { dest, label, .. } => {
                if let Some(index) = own.heading {
                    let shown = label.clone().unwrap_or_else(|| destination_text(dest));
                    facts.headings[index].text.push_str(&shown);
                }
            }
            Kind::SoftBreak | Kind::LineBreak => {
                if let Some(index) = own.heading {
                    facts.headings[index].text.push(' ');
                }
            }
            Kind::CodeBlock { closed: false, .. } if fenced(&node.kind) => {
                open_fences.push(TokenOwner::Node(ordinal));
            }
            _ => {}
        }
        frames.push(own);
        for child in node.owned().into_iter().rev() {
            stack.push((child, own));
        }
    }

    for token in tokens {
        let at = match token.owner {
            TokenOwner::Node(ordinal) => frames[ordinal as usize],
            TokenOwner::Container(depth) => heads[usize::from(depth)],
            TokenOwner::Tile => Frame::ROOT,
        };
        let (start, end) = rel(token.bounds);
        let mut modifiers = at.outer;
        match token.class {
            Class::Space => continue,
            Class::Content => {
                if at.category.is_none() {
                    continue;
                }
            }
            Class::Prefix => modifiers |= modifier::PREFIX,
            Class::Literal => modifiers |= modifier::LITERAL,
            Class::Delimiter(mark) => {
                modifiers |= modifier::DELIMITER;
                let flag = match mark.state {
                    MarkState::Paired => None,
                    MarkState::Unclosed => {
                        modifiers |= modifier::UNCLOSED;
                        Some(FlagCode::UnclosedDelimiter)
                    }
                    MarkState::Unmatched => {
                        modifiers |= modifier::UNMATCHED;
                        Some(FlagCode::UnmatchedDelimiter)
                    }
                    MarkState::Unresolved => {
                        modifiers |= modifier::UNRESOLVED;
                        if mark.role != MarkRole::Inner {
                            facts.brackets.push(Bracket {
                                start,
                                end,
                                open: mark.role == MarkRole::Open,
                            });
                        }
                        None
                    }
                };
                if let Some(code) = flag {
                    facts.flags.push(Flag { start, end, code });
                }
                if let Some(place) = open_fences.iter().position(|owner| *owner == token.owner) {
                    open_fences.remove(place);
                    facts.flags.push(Flag {
                        start,
                        end,
                        code: FlagCode::UnclosedFence,
                    });
                }
            }
        }
        facts.tokens.push(SemanticToken {
            start,
            end,
            category: at.category.unwrap_or(Category::TEXT),
            modifiers,
        });
    }

    facts.flags.sort_by_key(|flag| (flag.start, flag.end));
    facts
}

/// The frame of `head` inside `outer`, recording a heading that the part is
/// in.
fn head_frame(
    outer: Frame,
    head: &NodeHead,
    part: Bounds,
    base: usize,
    facts: &mut Facts,
) -> Frame {
    let mut frame = outer.inner(&head.shell.kind);
    if let Kind::Heading { level, .. } = head.shell.kind {
        frame.heading = Some(facts.headings.len());
        facts.headings.push(HeadingFact {
            level,
            start: 0,
            end: part.end - base,
            text: String::new(),
            continued: head.opener.is_none(),
        });
    }
    frame
}

/// The text of a destination, as a link shows it.
pub fn destination_text(dest: &Destination) -> String {
    match dest {
        Destination::Url(url) | Destination::Reference(url) => url.clone(),
        Destination::Cross { path, anchor } => match anchor {
            Some(anchor) => format!("{path}#{anchor}"),
            None => path.clone(),
        },
    }
}
