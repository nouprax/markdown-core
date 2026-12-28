//! One read of a part of a tile, turned into everything the server shows of
//! it (`docs/architecture/language-server.md` §3.4).
//!
//! Every offset in [`Facts`] is relative to the start of its part, so a part
//! that moves keeps its facts as they are.

use markdown_core::ast::{Bounds, Destination, Kind, Node};
use markdown_core::session::{
    Class, MarkRole, MarkState, NodeHead, Partner, TileNodes, Token, TokenOwner,
};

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
#[derive(Clone, Debug, PartialEq)]
pub struct HeadingFact {
    pub level: u8,
    /// From the first byte of the heading in this part to the last: of its
    /// opener and of the tokens it owns, so no container prefix before it
    /// and no blank line after it. A share that holds none of it has its
    /// start past its end.
    pub start: usize,
    pub end: usize,
    /// The text it shows in this part, in order.
    pub text: Vec<Shown>,
    /// This part goes on with a heading that an earlier part opened: of
    /// its tile, or of a tile before (the lines of a setext heading are
    /// tiles of their own).
    pub continued: bool,
}

/// A stretch of the text a heading shows: the literals of its inline
/// nodes.
#[derive(Clone, Debug, PartialEq)]
pub enum Shown {
    Text(String),
    /// The share of a code span or a formula that a cut parts: a raw text
    /// whose padding comes off its ends only once it is whole
    /// ([`Kind::fuse_raw`]). `open` and `close` are as [`LinkFact`]'s.
    Raw {
        kind: Kind,
        open: bool,
        close: bool,
    },
}

impl HeadingFact {
    fn show(&mut self, text: &str) {
        match self.text.last_mut() {
            Some(Shown::Text(last)) => last.push_str(text),
            _ => self.text.push(Shown::Text(text.to_owned())),
        }
    }
}

/// A link or an embed with a URL, or with the label of a definition.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LinkFact {
    pub start: usize,
    pub end: usize,
    /// The link opens in this part: the share holds its opening bracket,
    /// or text of the part comes before it. A share that does not goes on
    /// with a link that an earlier part opens: the link is longer than a
    /// part, and the shares are one ([`whole`]).
    pub open: bool,
    /// The link closes in this part: the share holds its closing bracket,
    /// or ends before the part does. One that does not goes on in the next
    /// part.
    pub close: bool,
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
    /// As [`LinkFact::open`].
    pub open: bool,
    /// As [`LinkFact::close`].
    pub close: bool,
}

/// What a link fact is, to tell the shares of one link from two links.
pub trait Share {
    fn bounds(&self) -> (usize, usize);
    /// The link opens in the part of this share ([`LinkFact::open`]).
    fn open(&self) -> bool;
    /// The link closes in the part of this share ([`LinkFact::close`]).
    fn close(&self) -> bool;
    /// The share `other`, which follows this one, is of the same link.
    fn same(&self, other: &Self) -> bool;
}

impl Share for LinkFact {
    fn bounds(&self) -> (usize, usize) {
        (self.start, self.end)
    }
    fn open(&self) -> bool {
        self.open
    }
    fn close(&self) -> bool {
        self.close
    }
    fn same(&self, other: &Self) -> bool {
        self.destination == other.destination
    }
}

impl Share for LabelFact {
    fn bounds(&self) -> (usize, usize) {
        (self.start, self.end)
    }
    fn open(&self) -> bool {
        self.open
    }
    fn close(&self) -> bool {
        self.close
    }
    fn same(&self, other: &Self) -> bool {
        self.label == other.label
    }
}

/// The links of `shares` (in source order, each with the absolute start of
/// its part) as wholes, in absolute bytes. A part holds its shares outer
/// before inner, and the shares that it does not open go on, outer before
/// inner, with those that the part before leaves open: each joins the
/// first of those left that names the same target, whatever is between
/// the two (a container prefix, an indent). A link longer than a part is
/// read as a share in each part (`O(N)`).
pub fn whole<T: Share>(shares: Vec<(usize, &T)>) -> Vec<(Bounds, &T)> {
    let mut out: Vec<(Bounds, &T)> = Vec::with_capacity(shares.len());
    // The links that the part before leaves open, outer first, and those
    // that this part does.
    let (mut active, mut next): (Vec<usize>, Vec<usize>) = (vec![], vec![]);
    let (mut part, mut cursor) = (None, 0);
    for (base, share) in shares {
        if part != Some(base) {
            if part.is_some() {
                active = core::mem::take(&mut next);
                cursor = 0;
            }
            part = Some(base);
        }
        let (start, end) = share.bounds();
        let bounds = Bounds::new(base + start, base + end);
        let joined = if share.open() {
            None
        } else {
            active[cursor..]
                .iter()
                .position(|&at| out[at].1.same(share))
                .map(|found| {
                    let at = active[cursor + found];
                    cursor += found + 1;
                    out[at].0.end = bounds.end;
                    at
                })
        };
        let at = joined.unwrap_or_else(|| {
            out.push((bounds, share));
            out.len() - 1
        });
        if !share.close() {
            next.push(at);
        }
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
#[derive(Clone, Debug, Default, PartialEq)]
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
    /// Whether the part has a bracket that the parser read as
    /// `Unresolved`: the tile may hold a reference that no definition
    /// resolves, which `Snapshot::unresolved_around` tells for the run of
    /// tiles it is in (and `Snapshot::unresolved_at` for a position).
    pub has_unresolved: bool,
}

/// What a node or a container gives the tokens it owns.
#[derive(Clone, Copy, Debug)]
struct Frame {
    category: Option<Category>,
    outer: u32,
    heading: Option<usize>,
    /// The node or container is a block that a fence closes, which can
    /// be missing: its opening fence is unclosed where no fence closes it.
    fenced: bool,
}

impl Frame {
    const ROOT: Self = Self {
        category: None,
        outer: 0,
        heading: None,
        fenced: false,
    };

    fn inner(self, kind: &Kind) -> Self {
        match Category::of(kind) {
            Some(category) => Self {
                category: Some(category),
                outer: self.outer | self.category.map_or(0, Category::style),
                heading: self.heading,
                fenced: fenced(kind),
            },
            None => Self {
                fenced: fenced(kind),
                ..self
            },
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

/// Whether a container of `kind` folds when it opens in a part. A path
/// holds containers and the leaves and rows that a cut parts: a cell, a
/// directive label and the nodes of text are always nodes of a part.
fn folds(kind: &Kind) -> bool {
    !matches!(
        kind,
        Kind::Paragraph { .. } | Kind::Heading { .. } | Kind::TableRow { .. }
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
    for (depth, head) in nodes.path.iter().enumerate() {
        frame = head_frame(frame, head, nodes.bounds, base, &mut facts);
        heads.push(frame);
        let depth = u16::try_from(depth).expect("a path deeper than u16");
        if head.opener.is_some() && folds(&head.shell.kind) {
            facts.opens.push(depth);
        }
    }

    // Frames of the nodes, by pre-order ordinal.
    let mut frames: Vec<Frame> = Vec::new();
    let mut stack: Vec<(&Node, Frame)> = nodes.nodes.iter().rev().map(|n| (n, frame)).collect();
    while let Some((node, outer)) = stack.pop() {
        let ordinal = u32::try_from(frames.len()).expect("more nodes than u32");
        let mut own = outer.inner(&node.kind);
        let (start, end) = rel(node.span);
        // A link, a code span or a formula starts with its opening
        // delimiter; a share of one that starts with anything else goes on
        // from a part before. Only these ask, and tokens are in source
        // order: a binary search, not a scan for each node.
        let raw = matches!(node.kind, Kind::Code { .. } | Kind::Formula { .. });
        let linked = matches!(node.kind, Kind::Link { .. } | Kind::Embed { .. });
        let shared = linked || raw;
        let at_start = tokens.partition_point(|token| token.bounds.start < node.span.start);
        let cut = tokens.partition_point(|token| token.bounds.start < node.span.end);
        let node_tokens = &tokens[at_start..cut];
        let mut apart_opens = 0usize;
        let mut apart_closes = 0usize;
        let mut has_inner_mark = false;
        if shared {
            for tok in node_tokens {
                if tok.owner == TokenOwner::Node(ordinal) {
                    if let Class::Delimiter(mark) = tok.class {
                        match (mark.role, mark.partner) {
                            (MarkRole::Open, Some(Partner::Apart)) => apart_opens += 1,
                            (MarkRole::Close, Some(Partner::Apart)) => apart_closes += 1,
                            (MarkRole::Inner, _) => has_inner_mark = true,
                            _ => {}
                        }
                    }
                }
            }
        }
        let empty_link_suffix = linked && node.owned().is_empty() && !has_inner_mark;
        // The opening delimiter is the node's own outer opener (not a `<dest>`
        // or `"title"` sub-delimiter inside a split link suffix, nor a share
        // that closes an `Apart` opener from a part before).
        let opens = shared
            && apart_closes == 0
            && node_tokens
                .iter()
                .take_while(|token| token.bounds.start == node.span.start)
                .any(|token| {
                    token.owner == TokenOwner::Node(ordinal)
                        && match token.class {
                            Class::Delimiter(mark) if mark.role == MarkRole::Open => {
                                match mark.partner {
                                    Some(Partner::Local(mate)) => {
                                        !empty_link_suffix
                                            && tokens
                                                .get(mate as usize)
                                                .is_some_and(|m| m.bounds.end == node.span.end)
                                    }
                                    Some(Partner::Apart) => {
                                        !empty_link_suffix || token.bounds.end == node.span.end
                                    }
                                    Some(Partner::Container(_)) => false,
                                    None => mark.state == MarkState::Unresolved,
                                }
                            }
                            _ => false,
                        }
                });
        // A share that goes on from a part before is the first text of its
        // part: only the prefixes of its containers and whitespace come
        // before it.
        let first = tokens[..at_start]
            .iter()
            .all(|token| matches!(token.class, Class::Prefix | Class::Space));
        let closes = shared
            && apart_opens == 0
            && node_tokens
                .iter()
                .rev()
                .take_while(|token| token.bounds.end >= node.span.end)
                .any(|token| {
                    token.bounds.end == node.span.end
                        && token.owner == TokenOwner::Node(ordinal)
                        && match token.class {
                            Class::Delimiter(mark) if mark.role == MarkRole::Close => {
                                match mark.partner {
                                    Some(Partner::Local(mate)) => {
                                        !empty_link_suffix
                                            && tokens
                                                .get(mate as usize)
                                                .is_some_and(|m| m.bounds.start == node.span.start)
                                    }
                                    Some(Partner::Apart) => true,
                                    Some(Partner::Container(_)) => false,
                                    None => mark.state == MarkState::Unresolved,
                                }
                            }
                            _ => false,
                        }
                });
        // A share that goes on in the next part runs to the end of this one.
        let (open, close) = (opens || !first, closes || node.span.end < nodes.bounds.end);
        match &node.kind {
            Kind::Heading { level, .. } => {
                own.heading = Some(facts.headings.len());
                // As a heading that a cut parts: what it owns widens it
                // from where it starts.
                facts.headings.push(HeadingFact {
                    level: *level,
                    start,
                    end: start,
                    text: vec![],
                    continued: false,
                });
            }
            Kind::Link { dest, title, .. } | Kind::Embed { dest, title, .. } => {
                if let Destination::Reference(label) = dest {
                    facts.labels.push(LabelFact {
                        start,
                        end,
                        label: label.clone(),
                        open,
                        close,
                    });
                }
                facts.links.push(LinkFact {
                    start,
                    end,
                    open,
                    close,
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
            Kind::Text { literal } => {
                if let Some(index) = own.heading {
                    facts.headings[index].show(literal);
                }
            }
            // A code span or a formula that a cut parts is whole only once
            // each share of it is read.
            Kind::Code { literal } | Kind::Formula { literal, .. } => {
                if let Some(index) = own.heading {
                    let heading = &mut facts.headings[index];
                    if open && close {
                        heading.show(literal);
                    } else {
                        heading.text.push(Shown::Raw {
                            kind: node.kind.clone(),
                            open,
                            close,
                        });
                    }
                }
            }
            // A cross link is a leaf: it shows its label, or else its
            // target.
            Kind::CrossLink { dest, label } | Kind::CrossEmbed { dest, label, .. } => {
                if let Some(index) = own.heading {
                    let shown = label.clone().unwrap_or_else(|| destination_text(dest));
                    facts.headings[index].show(&shown);
                }
            }
            // A topic is a leaf: it shows its name after its `#`.
            Kind::Topic { name } => {
                if let Some(index) = own.heading {
                    facts.headings[index].show(&format!("#{name}"));
                }
            }
            Kind::SoftBreak | Kind::LineBreak => {
                if let Some(index) = own.heading {
                    facts.headings[index].show(" ");
                }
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
        if token.class == Class::Space {
            continue;
        }
        // What a heading owns widens it: whitespace at its ends is not of
        // it.
        if let Some(index) = at.heading {
            let heading = &mut facts.headings[index];
            heading.start = heading.start.min(start);
            heading.end = heading.end.max(end);
        }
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
                    // The opening fence of a block that no fence closes.
                    MarkState::Unclosed if at.fenced => {
                        modifiers |= modifier::UNCLOSED;
                        Some(FlagCode::UnclosedFence)
                    }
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
                        facts.has_unresolved |= mark.role != MarkRole::Inner;
                        None
                    }
                };
                if let Some(code) = flag {
                    facts.flags.push(Flag { start, end, code });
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
        // The tokens it owns in the part widen it from where it opens; one
        // that goes on from a part before is none of this part until they
        // do (its start past its end).
        let (start, end) = head.opener.map_or((part.end - base, 0), |opener| {
            let at = opener.bounds.start - base;
            (at, at)
        });
        frame.heading = Some(facts.headings.len());
        facts.headings.push(HeadingFact {
            level,
            start,
            end,
            text: vec![],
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
