//! The one walk over the items of tiles that makes nodes of them.
//!
//! The items of a stretch of tiles open containers, put nodes in them and
//! close them. The peers of a scope that fuse ([`peer_fuses`]) make one
//! node together: a run. [`ScopeDriver`] walks the items of a stretch once,
//! with no recursion, and hands each container to a [`ScopeSink`] as a
//! [`Head`] and the nodes right in it, innermost first.
//!
//! What a run is as a whole is the sum of its parts ([`Peers`], the part
//! of a summary that is of the peers of a scope). The driver sums up the
//! parts that pass by; for
//! a run that goes on before or after the stretch, the tiles have the sum
//! ([`Reader::peers`]). So the whole document and one tile are read by the
//! same walk: the document is the stretch that no run leaves.
//!
//! [`peer_fuses`]: crate::session::scope::peer_fuses

use crate::ast::{Attributes, Bounds, Flow, Kind, Mode, Node, Note, Referent};
use crate::session::scope::{
    Balance, Blocks, DefRun, Depths, LeftBorder, Peers, Roots, ScopeStats, Spans,
};
use crate::session::tree::{
    anchor_text, clone_shifted, CloseTail, LeafLines, OpenHead, Spot, TextHost, TileItem, TileNode,
    TileRecord, TileTree,
};
use crate::sum::View;
use crate::text::TextStore;
use crate::to_ast::{comment_whole, metadata_whole, script_text};
use core::ops::Range;

const BLOCK_WHITESPACE: &[char] = &[' ', '\t', '\n', '\r'];

/// A node that reaches past what was read of a tile, as that read sees
/// it: a container that holds nodes of the read, or a node of the tile
/// that the read is a part of.
#[derive(Clone, Debug, PartialEq)]
pub struct NodeHead {
    /// The node, with its fields and none of the nodes it holds. Its span
    /// is empty, at zero: no head tells where its node is, so none
    /// changes when its node moves or is more, and the whole of it is
    /// asked for
    /// ([`Snapshot::container_bounds`][crate::session::Snapshot::container_bounds]).
    pub shell: Node,
    /// Which of the lists of nodes that `shell` holds takes what the read
    /// has of it after the nodes of its head
    /// ([`ContainerOpener::head_nodes`]), by its place among them: the
    /// title of a callout, the head of a table, the label of a directive
    /// and the term of a definition are `0` and the content after them
    /// `1`, each `: ` of a definition is one more, and a node that holds
    /// one list has `0`.
    pub slot: u32,
    /// How much nodes of that list are before the read, where the node
    /// counts them: the column of the first cell, in a row of a table.
    pub offset: Option<u32>,
    /// Whether the fence that closes the node is there, where a fence
    /// does: a fenced code block, a formula block, a directive. A node
    /// that no fence closes is closed.
    pub closed: bool,
    /// Present in the read that the node starts in.
    pub opener: Option<ContainerOpener>,
}

/// The start of a container, in the tile that holds it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ContainerOpener {
    /// From the start of the container to its first content in the tile.
    pub bounds: Bounds,
    /// How much nodes of [`TileNodes::nodes`][crate::session::TileNodes::nodes] are this container's title,
    /// label, term or head, not its content.
    pub head_nodes: u32,
}

/// The head of a node that is `kind` with nothing in it.
fn shown(
    kind: Kind,
    anchor: Option<String>,
    attributes: Attributes,
    opener: Option<ContainerOpener>,
) -> NodeHead {
    let mut shell = Node::new(kind, Bounds::new(0, 0));
    shell.anchor = anchor;
    shell.attributes = attributes;
    NodeHead {
        shell,
        slot: 0,
        offset: None,
        closed: true,
        opener,
    }
}

/// A container, as the stretch that was walked sees it.
pub(crate) struct Head {
    /// Its fields, with those of the whole container: also of what is of
    /// it outside the stretch.
    pub shown: NodeHead,
    /// The whole container.
    pub bounds: Bounds,
    /// Its share of the stretch.
    pub extent: Bounds,
    /// Whether it is a container with a prefix of its own on each line.
    pub frame: bool,
    /// The lines the stretch holds of it, when it is a fenced block.
    pub literal: Option<String>,
    /// How much of the nodes it holds in the stretch are its title, label,
    /// term or head: the first ones.
    pub lead: usize,
    /// Whether all of it is in the stretch, and it is a node of one tile:
    /// a row, or lines of a paragraph, that pieces of that tile hold.
    pub whole: bool,
}

/// What takes the containers of a walk.
pub(crate) trait ScopeSink {
    /// Whether the sink keeps no node of the pieces of a line between its
    /// first and its last: the walk then passes them by their summary.
    const PASSES: bool = false;

    /// What the sink keeps of a node.
    type Item;

    /// The complete node `rel` of a tile that starts at `base`.
    fn map_node(&mut self, rel: &Node, base: usize) -> Self::Item;

    /// A block identifier line after the node of `item` gives it the
    /// identifier `id`: the node then has `bounds`.
    fn name_node(&mut self, item: &mut Self::Item, id: &str, bounds: Bounds);

    /// The nodes `content` of lines of a paragraph, in a piece that starts
    /// at `base`, go on from `items`, the nodes of the lines before them:
    /// `open` of those are open at the end, each in the one before, and
    /// `seam` tells how the lines go on from them.
    fn lines(
        &mut self,
        items: &mut Vec<Self::Item>,
        open: usize,
        content: &[Node],
        seam: Seam,
        base: usize,
        text: &TextStore,
    );

    /// The lines of a paragraph that the walk starts in are in the nodes
    /// `heads` of its text, each in the one before: they open at `start`
    /// as far as the walk goes, and are the first of `items`.
    fn resume(&mut self, _items: &mut Vec<Self::Item>, _heads: Vec<Node>, _start: usize) {}

    /// The walk ends at `end` in `tails.len()` nodes of the text of a
    /// paragraph, which are open at the end of `items`, each in the one
    /// before: `tails` are what the pieces that close them hold of each,
    /// the innermost first.
    fn suspend(&mut self, _items: &mut Vec<Self::Item>, _tails: &[Node], _end: usize) {}

    /// The container `head` holds `items`: the nodes of its head first
    /// ([`ContainerOpener::head_nodes`]), then those of its content. What
    /// it is to the scope it is in goes to `out`.
    fn push_peer(&mut self, head: Head, items: Vec<Self::Item>, out: &mut Vec<Self::Item>);

    /// Whether the last of `items`, nodes of lines of a paragraph, is text
    /// that the text after it could go on in.
    fn tail_text(_items: &[Self::Item]) -> bool {
        false
    }

    /// The pieces that the walk passed after `items` end in text, or not.
    fn set_tail_text(_items: &mut [Self::Item], _text: bool) {}

    /// `count` nodes of a head are in pieces that the walk passed: they
    /// are counted, and none of `items`.
    fn passed(&mut self, _count: usize) {}
}

/// The sink that makes the node of each container.
pub(crate) struct AstSink;

impl ScopeSink for AstSink {
    type Item = Node;

    fn map_node(&mut self, rel: &Node, base: usize) -> Node {
        clone_shifted(rel, base).0
    }

    fn name_node(&mut self, item: &mut Node, id: &str, bounds: Bounds) {
        if item.anchor.is_none() {
            item.anchor = Some(id.to_string());
            item.span = bounds;
        }
    }

    fn lines(
        &mut self,
        items: &mut Vec<Node>,
        open: usize,
        content: &[Node],
        seam: Seam,
        base: usize,
        text: &TextStore,
    ) {
        fuse_lines(items, open, content, seam, base, text);
    }

    fn resume(&mut self, items: &mut Vec<Node>, heads: Vec<Node>, _: usize) {
        items.extend(nest(heads));
    }

    fn suspend(&mut self, items: &mut Vec<Node>, tails: &[Node], end: usize) {
        fuse_tails(items, tails, end);
    }

    fn push_peer(&mut self, head: Head, items: Vec<Node>, out: &mut Vec<Node>) {
        push_node(head, items, out);
    }
}

/// How the lines of a paragraph in a piece go on from the lines before
/// them.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Seam {
    /// How much of the nodes that are open before the lines end in them:
    /// the first nodes of the lines, each in the one before, are what the
    /// lines hold of those.
    pub closes: usize,
    /// The first text of the lines goes on with the last text before
    /// them: a piece was cut in the line there.
    pub text: bool,
    /// The first node of the lines is raw text that goes on from the last
    /// node before them, and is of one node with it: whether it ends in
    /// the lines.
    pub raw: Option<bool>,
    /// Where the whitespace starts that the lines before end with: a
    /// section of citations that ends where they do holds none of it.
    pub cut: usize,
    /// The innermost node of text that ends in the lines has none of its
    /// delimiters before them ([`TileRecord::mute`]): a citation of a key
    /// before them goes on in them with the bracket of its suffix, which
    /// is a byte of it.
    pub muted: bool,
}

/// The nodes that the node of a text which is open at `depth` holds: the
/// last node of `items` is open at `1`, the last it holds at `2`, and
/// `items` are at `0`.
fn list_at(items: &mut Vec<Node>, depth: usize) -> Option<&mut Vec<Node>> {
    let mut list = items;
    for _ in 0..depth {
        list = list.last_mut()?.inner_mut()?;
    }
    Some(list)
}

/// Take the nodes `content` of lines of a paragraph, in a piece that
/// starts at `base`, into `items`: the nodes of the lines before them, of
/// which `open` are open at the end. What the lines hold of a node that
/// is open goes into that node, which ends where the lines end it, with
/// the fields that its end tells: `text` is the text that they are in.
pub(crate) fn fuse_lines(
    items: &mut Vec<Node>,
    open: usize,
    content: &[Node],
    seam: Seam,
    base: usize,
    text: &TextStore,
) {
    // What the lines hold of each node that ends in them, outermost
    // first, and then what they hold in the innermost.
    let mut lists: Vec<&[Node]> = vec![content];
    while lists.len() <= seam.closes.min(open) {
        let Some(inner) = lists
            .last()
            .and_then(|list| list.first())
            .and_then(Node::lead)
        else {
            break;
        };
        lists.push(inner);
    }
    let closes = lists.len() - 1;
    for (level, list) in lists.into_iter().enumerate().rev() {
        let depth = open - closes + level;
        // What a superscript or a subscript holds is read as its text,
        // in whichever piece it is.
        let script = script_at(items, depth);
        let Some(into) = list_at(items, depth) else {
            return;
        };
        let mut rest = list;
        if let (Some(last), Some(first)) = (into.last_mut(), list.first()) {
            if level < closes {
                // The node that is open one level in ends here. The
                // citations of a bracket go on with those that the lines
                // hold of it, whose first is more of the last so far.
                if let (Some(citations), Kind::Cite { citations: more }) =
                    (last.cites_mut(), &first.kind)
                {
                    if let Some((first, others)) = more.split_first() {
                        fuse_cites(citations, first, base, (&seam, text));
                        citations.extend(others.iter().map(|node| clone_shifted(node, base).0));
                    }
                }
                last.end_as(first, base, |at| text.byte_at(at));
                rest = &list[1..];
            } else if let Some(whole) = seam.raw {
                fuse_raw(last, first, base, whole);
                rest = &list[1..];
            } else if seam.text && matches!(last.kind, Kind::Text { .. }) {
                if let Kind::Text { .. } = first.kind {
                    let mut more = [clone_shifted(first, base).0];
                    if script {
                        script_text(&mut more);
                    }
                    fuse_text(last, &more[0]);
                    rest = &list[1..];
                }
            }
        }
        let from = into.len();
        into.extend(rest.iter().map(|node| clone_shifted(node, base).0));
        if script {
            script_text(&mut into[from..]);
        }
    }
}

/// Whether a node of the text that is open at `depth` or less, at the end
/// of `items`, is a superscript or a subscript.
fn script_at(items: &[Node], depth: usize) -> bool {
    let mut list = items;
    for _ in 0..depth {
        let Some(node) = list.last() else {
            return false;
        };
        if matches!(node.kind, Kind::Superscript { .. } | Kind::Subscript { .. }) {
            return true;
        }
        let Some(inner) = node.inner() else {
            return false;
        };
        list = inner;
    }
    false
}

/// The nodes `heads` of a text, each in the one before, with nothing in
/// them.
pub(crate) fn nest(heads: Vec<Node>) -> Option<Node> {
    let mut inner: Option<Node> = None;
    for mut head in heads.into_iter().rev() {
        if let (Some(list), Some(node)) = (head.inner_mut(), inner.take()) {
            list.push(node);
        }
        inner = Some(head);
    }
    inner
}

/// The nodes of a text that are open at the end of `items`, each in the
/// one before, end at `end` as far as was read: `tails` tell the fields
/// that the end of each tells, the innermost first.
pub(crate) fn fuse_tails(items: &mut Vec<Node>, tails: &[Node], end: usize) {
    for (level, tail) in tails.iter().rev().enumerate() {
        let Some(node) = list_at(items, level).and_then(|list| list.last_mut()) else {
            return;
        };
        node.end_at(end);
        node.seal(tail);
    }
}

/// Take `first`, what a piece that starts at `base` holds of the citation
/// that is open at the end of `citations`, into that one. What the piece
/// holds in the part that goes on was taken before: where it holds no
/// byte of the citation, the part ended with the piece before, at `cut`;
/// a bracket of the piece that opens an empty suffix is a byte of it. A citation with no
/// key so far has its key and its suffix of `first`.
fn fuse_cites(
    citations: &mut [Node],
    first: &Node,
    base: usize,
    (seam, text): (&Seam, &TextStore),
) {
    let cut = seam.cut;
    let Some(last) = citations.last_mut() else {
        return;
    };
    // The call of a footnote is its label and holds no nodes: the piece
    // that ends it is told the label whole, and has where it ends.
    if let (
        Kind::Citation {
            referent: Referent::Footnote(Note::Label(label)),
            prefix,
            suffix,
        },
        Kind::Citation {
            referent: Referent::Footnote(Note::Label(told)),
            ..
        },
    ) = (&mut last.kind, &first.kind)
    {
        label.clone_from(told);
        prefix.clear();
        suffix.clear();
        last.span.end = base + first.span.end;
        return;
    }
    let had = last.has_key();
    // The bracket that opens the suffix of a key that a piece before has
    // is a byte of the citation, empty as the suffix may be: the lines
    // start in that citation, with none of its delimiters before, and
    // hold some of it. Where they hold none, the bracket opens a section
    // of its own.
    let opens = had && !first.has_key() && first.span.start < first.span.end && seam.muted;
    let ended = !opens && first.lead_part().is_none_or(Vec::is_empty);
    if ended {
        if let Some(list) = last.part_mut(had) {
            trim_to(list, cut, text);
        }
    }
    let found = match &first.kind {
        Kind::Citation {
            referent: Referent::Bib { key, mode },
            suffix,
            ..
        } if !had && !key.is_empty() => Some((key, mode, suffix)),
        _ => None,
    };
    let end = if ended && found.is_none() {
        cut
    } else {
        base + first.span.end
    };
    // A citation with no key so far was open where a line ended: it starts
    // with the first of what it holds, after the whitespace that the line
    // of that starts with.
    if !had {
        let held = last
            .part_mut(false)
            .and_then(|list| list.first().map(|node| node.span.start))
            .or_else(|| found.is_some().then_some(base + first.span.start));
        if let Some(start) = held {
            last.span.start = start;
        }
    }
    last.span.end = end.max(last.span.start);
    let (
        Some((key, mode, rest)),
        Kind::Citation {
            referent, suffix, ..
        },
    ) = (found, &mut last.kind)
    else {
        return;
    };
    // A key in a bracket that goes on is no author in the text.
    let mode = match mode {
        Mode::AuthorInText => Mode::Normal,
        other => *other,
    };
    *referent = Referent::Bib {
        key: key.clone(),
        mode,
    };
    suffix.extend(rest.iter().map(|node| clone_shifted(node, base).0));
}

/// End the nodes `nodes` at `cut`, where the whitespace starts that the
/// lines end with: those after it are none of them, and a text that it
/// is in ends there. A text before a line ending was read with none of
/// the spaces before that: those before `cut`, which `text` has, are its
/// own.
fn trim_to(nodes: &mut Vec<Node>, cut: usize, text: &TextStore) {
    let mut broken = false;
    while nodes.last().is_some_and(|node| node.span.start >= cut) {
        broken |= nodes
            .pop()
            .is_some_and(|node| matches!(node.kind, Kind::SoftBreak | Kind::LineBreak));
    }
    let Some(last) = nodes.last_mut() else {
        return;
    };
    let Kind::Text { literal } = &mut last.kind else {
        return;
    };
    if broken {
        let space = |at: usize| matches!(text.byte_at(at), Some(b' ' | b'\t'));
        let mut from = cut.min(last.span.end);
        while from > last.span.start && space(from - 1) {
            from -= 1;
        }
        literal.extend(
            (from..cut.min(last.span.end)).filter_map(|at| text.byte_at(at).map(char::from)),
        );
    } else {
        let over = last.span.end.saturating_sub(cut);
        literal.truncate(literal.len().saturating_sub(over));
    }
    last.span.end = last.span.end.min(cut);
}

/// Take the raw text `rel` of a piece that starts at `base` into `last`,
/// what the pieces before hold of it. `whole` tells that it ends here:
/// what comes after its closer is then of the node.
fn fuse_raw(last: &mut Node, rel: &Node, base: usize, whole: bool) {
    if !last.kind.fuse_raw(&rel.kind, whole) {
        return;
    }
    last.span.end = base + rel.span.end;
    if whole {
        last.anchor.clone_from(&rel.anchor);
        last.attributes = rel.attributes.clone();
    }
}

/// Take the text `next` into `last`, the text before it.
fn fuse_text(last: &mut Node, next: &Node) {
    if let (Kind::Text { literal: value }, Kind::Text { literal: more }) =
        (&mut last.kind, &next.kind)
    {
        value.push_str(more);
        last.span.end = next.span.end;
    }
}

/// The node that the container `head` is with `items` in it: the nodes of
/// its head first, then those of its content. It goes to `out`, the nodes
/// of the scope it is in.
pub(crate) fn push_node(head: Head, mut items: Vec<Node>, out: &mut Vec<Node>) {
    let rest = items.split_off(head.lead.min(items.len()));
    let NodeHead {
        mut shell, slot, ..
    } = head.shown;
    let kind = match core::mem::replace(&mut shell.kind, Kind::ThematicBreak) {
        Kind::Callout {
            variant, collapsed, ..
        } => Kind::Callout {
            variant,
            collapsed,
            title: (!items.is_empty()).then_some(items),
            content: rest,
        },
        Kind::List {
            flavor,
            start,
            delimiter,
            tight,
            ..
        } => Kind::List {
            flavor,
            start,
            delimiter,
            tight,
            items: rest,
        },
        Kind::ListItem { status, .. } => Kind::ListItem {
            status,
            content: rest,
        },
        Kind::Table { columns, .. } => Kind::Table {
            columns,
            head: items,
            content: rest,
        },
        Kind::TableRow { .. } => Kind::TableRow { cells: rest },
        Kind::CodeBlock {
            info,
            language,
            fenced,
            closed,
            ..
        } => Kind::CodeBlock {
            info,
            language,
            literal: head.literal.unwrap_or_default(),
            fenced,
            closed,
        },
        Kind::FormulaBlock { .. } => Kind::FormulaBlock {
            literal: head
                .literal
                .unwrap_or_default()
                .trim_matches(BLOCK_WHITESPACE)
                .to_string(),
        },
        Kind::HtmlBlock { .. } => Kind::HtmlBlock {
            literal: head.literal.unwrap_or_default(),
        },
        Kind::Comment { .. } => Kind::Comment {
            literal: head.literal.unwrap_or_default(),
        },
        Kind::Metadata { .. } => metadata_whole(&head.literal.unwrap_or_default()),
        Kind::Paragraph { .. } => Kind::Paragraph { content: rest },
        Kind::Heading { level, .. } => Kind::Heading {
            level,
            content: rest,
        },
        Kind::TableCell { .. } => Kind::TableCell { content: rest },
        Kind::Footnote { label, .. } => Kind::Footnote {
            label,
            content: rest,
        },
        Kind::DirectiveBlock { name, .. } => Kind::DirectiveBlock {
            name,
            label: items.pop().map(Box::new),
            content: rest,
        },
        Kind::DefinitionList { .. } => Kind::DefinitionList { definitions: rest },
        Kind::Definition { compact, .. } if slot <= 1 => Kind::Definition {
            term: items,
            bodies: vec![rest],
            compact,
        },
        Kind::Definition { .. } => {
            // One more `: ` of the definition before it.
            if let Some(Kind::Definition { bodies, .. }) = out.last_mut().map(|node| &mut node.kind)
            {
                bodies.push(rest);
            }
            return;
        }
        other => other,
    };
    shell.kind = kind;
    shell.span = head.bounds;
    out.push(shell);
}

/// A container that is open in the walk.
struct Frame<'a> {
    /// What opened it, and the start of the tile of that.
    open: Spot,
    base: usize,
    head: &'a OpenHead,
    /// Where its share of the stretch starts.
    from: usize,
    /// Whether it opened in the stretch.
    local: bool,
    /// Its place among the `: ` of its definition, when the walk knows;
    /// the column of its first cell in the stretch, when it is a row.
    index: u32,
}

impl Frame<'_> {
    /// How much cells of a row its table has a column for from the first
    /// one in the stretch on: those after are of no column, and are in no
    /// row.
    fn room(&self) -> Option<usize> {
        match self.head {
            OpenHead::TableRow { columns, .. } => Some(columns.saturating_sub(self.index as usize)),
            _ => None,
        }
    }
}

/// One `: ` of a definition, which waits for the end of its definition.
struct Held<I> {
    spot: Spot,
    index: u32,
    extent: Bounds,
    heads: Option<u32>,
    items: Vec<I>,
}

/// The definition whose `: ` pass by.
struct Def {
    start: usize,
    compact: bool,
    /// How many `: ` it has so far.
    count: u32,
}

/// Peers of one scope that fuse.
struct Run<'a, I> {
    /// The first of them in the stretch, and the start of its tile.
    spot: Spot,
    base: usize,
    item: &'a TileItem,
    /// The whole run, and the item after it, when the tiles told: its
    /// first peer may be before the stretch.
    whole: Option<(Whole<'a>, Spot)>,
    /// What its parts sum up to, when they are all in the stretch so far.
    fold: Peers,
    /// The nodes right in the node it makes.
    items: Vec<I>,
    /// Its share of the stretch.
    extent: Option<Bounds>,
    /// The identifier that a block identifier line of the stretch gave it.
    anchor: Option<String>,
    /// The lines of it in the stretch, when it is a fenced block.
    literal: Option<String>,
    /// The last lines of it in the stretch, when it is a paragraph.
    tail: Option<&'a Node>,
    /// How much nodes of its text are open at the end of `items`, each in
    /// the one before, when it is a paragraph.
    open: usize,
    /// Where the whitespace starts that its last lines in the stretch end
    /// with.
    cut: usize,
    /// Whether the stretch has its first line and its last, when it is a
    /// paragraph: none is before its first lines here, and none after its
    /// last.
    ends: (bool, bool),
    def: Option<Def>,
    held: Vec<Held<I>>,
    /// How much of `items` are of the head of the node: the first ones.
    lead: usize,
    /// The columns that the rows in `items` have cells in, from the first
    /// to past the last, when it is a table.
    columns: Option<(usize, usize)>,
    /// Whether the stretch has each cell of the head row, when that row is
    /// in more than one piece and the node is its table.
    row: Option<bool>,
    /// How much nodes right in its text are in pieces that the walk passed
    /// by their summary ([`Roots`]): none of them is in `items`.
    passed: usize,
}

impl<'a, I> Run<'a, I> {
    fn new(spot: Spot, base: usize, item: &'a TileItem, whole: Option<(Whole<'a>, Spot)>) -> Self {
        Self {
            spot,
            base,
            item,
            whole,
            fold: Peers::default(),
            items: vec![],
            extent: None,
            anchor: None,
            literal: None,
            tail: None,
            open: 0,
            cut: 0,
            ends: (false, false),
            def: None,
            held: vec![],
            lead: 0,
            columns: None,
            row: None,
            passed: 0,
        }
    }

    /// The rows in `items` have cells in the columns `from..to`.
    fn span(&mut self, from: usize, to: usize) {
        let (first, last) = self.columns.unwrap_or((from, to));
        self.columns = Some((first.min(from), last.max(to)));
    }

    /// Widen its share of the stretch.
    fn stretch(&mut self, start: usize, end: usize) {
        let (start, end) = self.extent.map_or((start, end), |extent| {
            (extent.start.min(start), extent.end.max(end))
        });
        self.extent = Some(Bounds::new(start, end.max(start)));
    }
}

/// One scope that is open in the walk: the document, or the content of a
/// container.
struct Level<'a, I> {
    frame: Option<Frame<'a>>,
    /// The nodes right in it.
    items: Vec<I>,
    /// The peers at its end, which the next one may fuse with.
    run: Option<Run<'a, I>>,
    /// What its items in the stretch sum up to.
    total: Peers,
    /// Whether a peer of it may be before the stretch, and none was in
    /// the stretch so far.
    lead: bool,
    /// How much of its items are of its head and came as lines of their
    /// own: those of the title of a callout.
    heads: usize,
}

impl<'a, I> Level<'a, I> {
    fn new(frame: Option<Frame<'a>>, lead: bool) -> Self {
        Self {
            frame,
            items: vec![],
            run: None,
            total: Peers::default(),
            lead,
            heads: 0,
        }
    }
}

fn narrow_wide(count: usize) -> u32 {
    u32::try_from(count).unwrap_or(u32::MAX)
}

/// What `sink` keeps of `node` of a tile that starts at `base`, with
/// `cursor` moved past the node.
fn place<S: ScopeSink>(sink: &mut S, cursor: &mut usize, node: &Node, base: usize) -> S::Item {
    *cursor = (*cursor).max(base + node.span.end);
    sink.map_node(node, base)
}

fn opener(start: usize, heads: u32) -> ContainerOpener {
    ContainerOpener {
        bounds: Bounds::new(start, start),
        head_nodes: heads,
    }
}

/// The walk over the items of a stretch of tiles.
pub(crate) struct ScopeDriver<'a, 'b, S: ScopeSink> {
    reader: &'b Reader<'a>,
    sink: &'b mut S,
    /// The first tile of the stretch, and the tile past its last.
    first: usize,
    past: usize,
    /// Where the stretch starts and ends.
    onset: usize,
    stop: usize,
    levels: Vec<Level<'a, S::Item>>,
    /// Where the last item ended.
    cursor: usize,
}

impl<'a, 'b, S: ScopeSink> ScopeDriver<'a, 'b, S> {
    /// Walk the tiles `tiles`: the containers go to `sink`, and the nodes
    /// right in the document come back, the metadata of the document
    /// first when the stretch holds it.
    pub(crate) fn run(
        reader: &'b Reader<'a>,
        tiles: Range<usize>,
        sink: &'b mut S,
    ) -> Vec<S::Item> {
        let tree = reader.tree;
        let (start, entry) = tree
            .tile_at(tiles.start)
            .map_or((tree.total_bytes(), 0), |(start, rec)| {
                (start, rec.entry_state.depth())
            });
        let stop = tree
            .tile_at(tiles.end)
            .map_or(tree.total_bytes(), |(stop, _)| stop);
        let mut driver = Self {
            reader,
            sink,
            first: tiles.start,
            past: tiles.end,
            onset: start,
            stop,
            levels: vec![Level::new(None, tiles.start > 0)],
            cursor: start,
        };
        for depth in 0..entry {
            if driver.resume(depth, start).is_none() {
                break;
            }
        }
        let mut base = start;
        let mut tile = tiles.start;
        let mut records = tree.records(tile);
        // Raw text that is open where a piece starts holds lines of the
        // piece as they are written: the piece that opened it tells what
        // it is.
        let mut raw = tree.raw_at(tile);
        let mut opener: Option<&'a TileRecord> = None;
        while tile < tiles.end {
            let Some(rec) = records.next() else {
                break;
            };
            let enter = raw;
            let veiled = rec.veiled().filter(|_| enter).map(|(item, _)| item);
            if veiled.is_some() && opener.is_none() {
                opener = reader
                    .raw_opener(tile)
                    .and_then(|at| tree.tile_at(at))
                    .map(|(_, rec)| &**rec);
            }
            let pieces = rec.views::<Peers>(enter);
            for (index, (item, piece)) in rec.rel_items.iter().zip(pieces).enumerate() {
                let spot = Spot { tile, item: index };
                match item {
                    TileItem::ItemStep { .. } => driver.fold(&piece),
                    TileItem::Open(head) => {
                        driver.peer(spot, base, item, &piece);
                        driver.enter(spot, base, head);
                    }
                    TileItem::Node(node) => {
                        let starts = driver.peer(spot, base, item, &piece);
                        let held = opener
                            .filter(|_| veiled == Some(index))
                            .and_then(|opener| rec.veil(opener, base, reader.text));
                        driver.node(spot, base, node, (starts, held));
                    }
                    TileItem::Close(tail) => driver.close(base, tail, &piece),
                }
            }
            let seen = rec.cached_stats.lex(enter);
            raw = seen.open;
            if seen.shared.opens > 0 {
                opener = Some(&**rec);
            } else if !raw {
                opener = None;
            }
            driver.fold(&rec.tail_as(enter));
            base += rec.tile_bytes;
            tile += 1;
            if S::PASSES && !rec.ends_tile(enter) {
                if let Some(stop) = driver.pass(tile, tiles.end, &mut base) {
                    tile = stop;
                    records = tree.records(tile);
                    raw = tree.raw_at(tile);
                    opener = None;
                }
            }
        }
        driver.finish()
    }

    /// Pass the pieces from `from` on that are before the last piece of
    /// their line, and before `end`: they start in the line and end in
    /// it, so they open and close no container, and their nodes are of
    /// the innermost scope: they go on with its run or are whole in it. Their summary is summed up, and
    /// `base` moved past them. Tells where the walk goes on, when a piece
    /// was passed.
    fn pass(&mut self, from: usize, end: usize, base: &mut usize) -> Option<usize> {
        let tree = self.reader.tree;
        let last = tree.tile_pieces(tree.tile_of(from)?)?.end - 1;
        let stop = last.min(end);
        if stop <= from {
            return None;
        }
        let (sum, (text, roots)): (Peers, (Spans, Roots)) = tree.sum_as(from..stop);
        if sum.balance != Balance::default() {
            return None;
        }
        let raw = tree.raw_at(from);
        debug_assert!(
            tree.records(from).take(stop - from).all(|rec| rec
                .rel_items
                .iter()
                .all(|item| matches!(item, TileItem::Node(_) | TileItem::ItemStep { .. }))),
            "a piece in a line opens and closes no container"
        );
        // The last leaf of the pieces: the text of a line goes on in it,
        // and that of a cell ends in it or goes on.
        let (start, rec) = tree.tile_at(stop - 1)?;
        let last =
            rec.rel_items
                .len()
                .checked_sub(1)
                .and_then(|index| match &rec.rel_items[index] {
                    item @ TileItem::Node(TileNode::Leaf { node, open, .. }) => {
                        Some((index, item, node, *open))
                    }
                    _ => None,
                });
        let depth = self.levels.len() - 1;
        let until = Spot {
            tile: stop,
            item: 0,
        };
        let fuses = self.levels[depth]
            .run
            .as_ref()
            .is_some_and(|run| match &run.whole {
                Some((_, past)) => until <= *past,
                None => run.fold.then(&sum).blocks_from(depth, depth) == Some(1),
            });
        if fuses {
            self.fold(&sum);
            let reader = self.reader;
            // The nodes of the text that the pieces close and leave open.
            if let Some(run) = self.levels[depth].run.as_mut() {
                // The nodes right in the text that the pieces hold: what
                // they hold of a node that is open is none of them, and
                // neither is a first node that goes on with the last.
                if roots.live && run.open == roots.spans.closes as usize {
                    // Only a node of the pieces can go on with the last.
                    let continues = run.open == 0
                        && roots.count > 0
                        && ((raw && roots.raw_in)
                            || (!raw && S::tail_text(&run.items) && roots.text_in));
                    run.passed += (roots.count - u32::from(continues)) as usize;
                    if roots.spans.opens == 0 {
                        S::set_tail_text(&mut run.items, roots.text_out);
                    }
                }
                run.open =
                    run.open.saturating_sub(text.spans.closes as usize) + text.spans.opens as usize;
                if let Some((_, _, node, open)) = last {
                    run.ends.1 = !open;
                    run.tail = Some(node);
                    run.stretch(start + node.span.end, start + node.span.end);
                } else if run.tail.is_some() && !run.ends.1 {
                    // The last of the pieces holds none of the leaf that
                    // was open (cells that a row has too much of are no
                    // nodes): where it ends in them, the tiles tell.
                    let ended = reader
                        .peers(run.spot, depth)
                        .filter(|(_, past)| *past <= until);
                    if let Some((whole, _)) = ended {
                        run.ends.1 = true;
                        run.tail = whole.tail.or(run.tail);
                        run.stretch(whole.bounds.end, whole.bounds.end);
                    }
                }
            }
        } else {
            // A peer ends in the pieces: the run before them is whole,
            // each peer that is whole in them is passed, and a leaf that
            // they leave open is a run that starts in them.
            let reader = self.reader;
            if let Some(run) = self.levels[depth].run.as_mut() {
                // A leaf that was open ends in them.
                let ended = (run.tail.is_some() && !run.ends.1)
                    .then(|| reader.peers(run.spot, depth))
                    .flatten();
                if let Some((whole, _)) = ended {
                    run.ends.1 = true;
                    run.tail = whole.tail.or(run.tail);
                    run.stretch(whole.bounds.end, whole.bounds.end);
                }
            }
            self.flush(depth, true);
            self.levels[depth].run = None;
            self.fold(&sum);
            if let Some((index, item, node, true)) = last {
                let spot = Spot {
                    tile: stop - 1,
                    item: index,
                };
                let whole = self.reader.peers(spot, depth);
                let first = whole.as_ref().map(|(whole, _)| whole.first.tile);
                let mut run = Run::new(spot, start, item, whole);
                run.open = tree
                    .sum_as::<Spans>(first.unwrap_or(stop - 1).max(from)..stop)
                    .spans
                    .opens as usize;
                run.ends = (first.is_some_and(|first| first >= from), false);
                run.tail = Some(node);
                run.stretch(start + node.span.end, start + node.span.end);
                self.levels[depth].run = Some(run);
            }
            self.levels[depth].lead = false;
        }
        *base += sum.bytes;
        self.cursor = self.cursor.max(*base);
        Some(stop)
    }

    /// Sum `piece` up in the innermost scope.
    fn fold(&mut self, piece: &Peers) {
        let Some(level) = self.levels.last_mut() else {
            return;
        };
        level.total = level.total.then(piece);
        if let Some(run) = level.run.as_mut().filter(|run| run.whole.is_none()) {
            run.fold = run.fold.then(piece);
        }
    }

    /// The container that is open at `depth` where the stretch starts.
    fn resume(&mut self, depth: usize, start: usize) -> Option<()> {
        let reader = self.reader;
        let open = reader.open_of(self.first, depth)?;
        let (base, item) = reader.item(open)?;
        let TileItem::Open(head) = item else {
            return None;
        };
        let whole = reader.peers(open, depth)?;
        let level = self.levels.last_mut()?;
        level.run = Some(Run::new(open, base, item, Some(whole)));
        level.lead = false;
        // The cells of a row that are before the stretch.
        let index = match (head, self.reader.tree.tile_at(self.first)) {
            (OpenHead::TableRow { .. }, Some(_)) => {
                narrow_wide(self.reader.tree.cells_before(self.first))
            }
            _ => 0,
        };
        let frame = Frame {
            open,
            base,
            head,
            from: start,
            local: false,
            index,
        };
        self.levels.push(Level::new(Some(frame), true));
        Some(())
    }

    /// The item at `spot`, which sums up to `piece`, is a peer of the
    /// innermost scope: it is of the run at the end of that scope when it
    /// fuses, and else starts one. Tells whether it is the first of its run.
    fn peer(&mut self, spot: Spot, base: usize, item: &'a TileItem, piece: &Peers) -> bool {
        let depth = self.levels.len() - 1;
        let fuses = self.levels[depth]
            .run
            .as_ref()
            .is_some_and(|run| match &run.whole {
                Some((_, until)) => spot < *until,
                None => run.fold.then(piece).blocks_from(depth, depth) == Some(1),
            });
        let mut starts = false;
        if fuses {
            if piece.scope.first == LeftBorder::DefTerm {
                // The definition before this one is whole.
                self.settle(depth, true);
            }
        } else {
            self.flush(depth, true);
            let level = &mut self.levels[depth];
            let whole = if level.lead && piece.scope.first.can_fuse() {
                self.reader.peers(spot, depth)
            } else {
                None
            };
            starts = whole.as_ref().is_none_or(|(whole, _)| whole.first == spot);
            level.run = Some(Run::new(spot, base, item, whole));
        }
        self.levels[depth].lead = false;
        self.fold(piece);
        starts
    }

    /// A container opens at `spot`.
    fn enter(&mut self, spot: Spot, base: usize, head: &'a OpenHead) {
        let depth = self.levels.len() - 1;
        let from = match head {
            OpenHead::Callout { rel_start, .. }
            | OpenHead::ListItem { rel_start, .. }
            | OpenHead::Directive { rel_start, .. }
            | OpenHead::Footnote { rel_start, .. }
            | OpenHead::Definition { rel_start, .. }
            | OpenHead::TableRow { rel_start, .. } => base + rel_start,
            // One more `: ` starts where the one before it ended.
            OpenHead::PeerDefBody { .. } => self.cursor,
        };
        let mut index = 0;
        if let Some(run) = self.levels[depth].run.as_mut() {
            match head {
                OpenHead::Definition {
                    rel_start, compact, ..
                } => {
                    run.def = Some(Def {
                        start: base + rel_start,
                        compact: *compact,
                        count: 1,
                    });
                }
                OpenHead::PeerDefBody { .. } => {
                    if let Some(def) = &mut run.def {
                        index = def.count;
                        def.count += 1;
                    }
                }
                _ => {}
            }
        }
        let frame = Frame {
            open: spot,
            base,
            head,
            from,
            local: true,
            index,
        };
        let mut level = Level::new(Some(frame), false);
        let heads: &[Node] = match head {
            OpenHead::Callout { rel_title, .. } => rel_title.as_deref().unwrap_or_default(),
            OpenHead::Directive { rel_label, .. } => {
                rel_label.as_deref().map_or(&[], core::slice::from_ref)
            }
            OpenHead::Definition { rel_term, .. } => rel_term,
            _ => &[],
        };
        for node in heads {
            level
                .items
                .push(place(self.sink, &mut self.cursor, node, base));
        }
        self.levels.push(level);
    }

    /// A complete item of the innermost scope: `starts` tells whether it
    /// is the first of its run, and `held` is what raw text that is open
    /// before it holds of it, where it is lines that the raw text holds as
    /// they are written.
    #[allow(clippy::too_many_lines)]
    fn node(
        &mut self,
        spot: Spot,
        base: usize,
        node: &'a TileNode,
        (starts, held): (bool, Option<Node>),
    ) {
        let Self {
            levels,
            cursor,
            sink,
            reader,
            ..
        } = self;
        let Some(run) = levels.last_mut().and_then(|level| level.run.as_mut()) else {
            return;
        };
        match node {
            TileNode::Block(node) => run.items.push(place(*sink, cursor, node, base)),
            TileNode::ListItem { node, .. } => {
                run.stretch(base + node.span.start, base + node.span.end);
                run.items.push(place(*sink, cursor, node, base));
            }
            TileNode::TableRow { node } => {
                run.stretch(base + node.span.start, base + node.span.end);
                run.items.push(place(*sink, cursor, node, base));
                run.span(0, usize::MAX);
            }
            TileNode::Definition(node) => {
                let Kind::Definition {
                    term,
                    bodies,
                    compact,
                } = &node.kind
                else {
                    return;
                };
                let (start, end) = (base + node.span.start, base + node.span.end);
                run.def = Some(Def {
                    start,
                    compact: *compact,
                    count: 1,
                });
                let mut items = Vec::with_capacity(term.len());
                for node in term.iter().chain(bodies.iter().flatten()) {
                    items.push(place(*sink, cursor, node, base));
                }
                *cursor = (*cursor).max(end);
                run.stretch(start, end);
                run.held.push(Held {
                    spot,
                    index: 0,
                    extent: Bounds::new(start, end.max(start)),
                    heads: Some(narrow_wide(term.len())),
                    items,
                });
            }
            TileNode::PeerDefBody {
                rel_end, content, ..
            } => {
                let mut index = 0;
                if let Some(def) = &mut run.def {
                    index = def.count;
                    def.count += 1;
                }
                // One more `: ` starts where the one before it ended.
                let from = *cursor;
                let end = base + content.last().map_or(*rel_end, Node::end).max(*rel_end);
                let mut items = Vec::with_capacity(content.len());
                for node in content {
                    items.push(place(*sink, cursor, node, base));
                }
                *cursor = (*cursor).max(end);
                run.stretch(from, end);
                run.held.push(Held {
                    spot,
                    index,
                    extent: Bounds::new(from, end.max(from)),
                    heads: None,
                    items,
                });
            }
            TileNode::TableStart { rel_span, head, .. } => {
                run.items.push(place(*sink, cursor, head, base));
                run.lead = 1;
                run.span(0, usize::MAX);
                *cursor = (*cursor).max(base + rel_span.end);
                run.stretch(base + rel_span.start, base + rel_span.end);
            }
            TileNode::TableRule { rel_span, .. } => {
                *cursor = (*cursor).max(base + rel_span.end);
                run.stretch(base + rel_span.start, base + rel_span.end);
            }
            TileNode::Leaf {
                node,
                resumed,
                open,
                lines: LeafLines::Raw { text, .. },
                ..
            } => {
                // The lines go on where the ones before them ended.
                run.literal.get_or_insert_with(String::new).push_str(text);
                *cursor = (*cursor).max(base + node.span.end);
                run.stretch(base + node.span.start, base + node.span.end);
                if run.tail.is_none() {
                    run.ends.0 = !*resumed;
                }
                run.ends.1 = !*open;
                run.tail = Some(node);
            }
            TileNode::Leaf {
                node,
                seam,
                resumed,
                open,
                lines:
                    LeafLines::Text {
                        lead,
                        tail,
                        spans,
                        rest,
                        mute,
                        ..
                    },
            } => {
                // Each line ends with the node of its line ending.
                let (Kind::Paragraph { content }
                | Kind::Heading { content, .. }
                | Kind::TableCell { content }) = &node.kind
                else {
                    return;
                };
                // The nodes of the text that the lines before the stretch
                // left open.
                if run.tail.is_none() && *resumed {
                    let heads = reader.heads(spot.tile, base + node.span.start);
                    run.open = heads.len();
                    sink.resume(&mut run.items, heads, base + node.span.start);
                }
                if let Some(held) = held {
                    // The lines are of the node of the raw text, and of
                    // nothing else.
                    let seam = Seam {
                        closes: 0,
                        text: *seam,
                        raw: Some(false),
                        cut: run.cut,
                        muted: mute.0,
                    };
                    let content = core::slice::from_ref(&held);
                    sink.lines(&mut run.items, run.open, content, seam, base, reader.text);
                    run.cut = base + node.span.end;
                } else {
                    // The first text of a tile that starts in a line is of
                    // one node with the last text before it.
                    // Raw text that goes on from the piece before is of one
                    // node with what is there of it, and ends here where it
                    // is not all that the piece holds.
                    let closes = (spans.closes as usize).min(run.open);
                    let seam = Seam {
                        closes,
                        text: *seam,
                        raw: lead.then_some(!(*tail && closes == 0 && content.len() == 1)),
                        cut: run.cut,
                        muted: mute.0,
                    };
                    sink.lines(&mut run.items, run.open, content, seam, base, reader.text);
                    run.open = run.open - closes + spans.opens as usize;
                    run.cut = (base + node.span.end).saturating_sub(*rest);
                }
                *cursor = (*cursor).max(base + node.span.end);
                run.stretch(base + node.span.start, base + node.span.end);
                if run.tail.is_none() {
                    run.ends.0 = !*resumed;
                }
                run.ends.1 = !*open;
                run.tail = Some(node);
            }
            TileNode::AnchorLine {
                rel_id_span,
                rel_line_span,
                id,
                ..
            } => {
                let name = Bounds::new(base + rel_id_span.start, base + rel_id_span.end);
                if starts {
                    // It gives its identifier to no peer: it is text.
                    let node = anchor_text(id, *rel_id_span, *rel_line_span);
                    run.items.push(place(*sink, cursor, &node, base));
                } else {
                    run.anchor = Some(id.clone());
                    *cursor = (*cursor).max(name.end);
                    run.stretch(name.start, name.end);
                }
            }
        }
    }

    /// The innermost container closes with `tail`, in a tile that starts
    /// at `base`: `piece` sums `tail` up.
    fn close(&mut self, base: usize, tail: &CloseTail, piece: &Peers) {
        if self.levels.len() < 2 {
            return;
        }
        self.flush(self.levels.len() - 1, true);
        let Some(mut level) = self.levels.pop() else {
            return;
        };
        // A row has a cell for each column of its table, and no more: a
        // absent one takes its last byte. A sink that passes pieces drops
        // the cells of a whole row.
        if let (CloseTail::TableRow { rel_end }, Some(room)) =
            (tail, level.frame.as_ref().and_then(Frame::room))
        {
            if !(S::PASSES && level.frame.as_ref().is_some_and(|frame| frame.local)) {
                let cell = Node::new(
                    Kind::TableCell { content: vec![] },
                    Bounds::new(rel_end.saturating_sub(1), *rel_end),
                );
                level.items.truncate(room);
                while level.items.len() < room {
                    level
                        .items
                        .push(place(self.sink, &mut self.cursor, &cell, base));
                }
            }
        }
        let end = base
            + match tail {
                CloseTail::Callout { rel_end }
                | CloseTail::Directive { rel_end, .. }
                | CloseTail::Footnote { rel_end }
                | CloseTail::DefBody { rel_end }
                | CloseTail::TableRow { rel_end, .. } => *rel_end,
                CloseTail::ListItem { rel_item_end, .. } => *rel_item_end,
            };
        let total = level.total.then(piece);
        self.cursor = self.cursor.max(end);
        self.leave(level, Some(end));
        self.fold(&total);
    }

    /// The container of `level` is whole as far as the stretch goes: it
    /// ended at `end`, or is open where the stretch ends. It is a part of
    /// the run at the end of the scope it is in.
    fn leave(&mut self, level: Level<'a, S::Item>, end: Option<usize>) {
        let reader = self.reader;
        let Some(frame) = level.frame else {
            return;
        };
        let depth = self.levels.len() - 1;
        let stop = end.map_or(self.stop, |_| self.cursor);
        let extent = Bounds::new(frame.from, stop.max(frame.from));
        let Some(run) = self.levels[depth].run.as_mut() else {
            return;
        };
        run.stretch(extent.start, extent.end);
        match frame.head {
            OpenHead::Callout { .. } | OpenHead::Directive { .. } | OpenHead::Footnote { .. } => {
                // The run is this container.
                let mut items = level.items;
                run.items.append(&mut items);
                run.lead += level.heads;
            }
            OpenHead::ListItem {
                rel_start,
                status,
                anchor,
                ..
            } => {
                let start = frame.base + rel_start;
                // The item ends before the blank lines that its list has
                // after it.
                let end = end.unwrap_or_else(|| reader.item_end(frame.open));
                let head = Head {
                    shown: shown(
                        Kind::ListItem {
                            status: *status,
                            content: vec![],
                        },
                        anchor
                            .clone()
                            .or_else(|| reader.name_of(frame.open).map(str::to_string)),
                        Attributes::default(),
                        frame.local.then(|| opener(start, 0)),
                    ),
                    bounds: Bounds::new(start, end.max(start)),
                    extent,
                    frame: true,
                    literal: None,
                    lead: 0,
                    whole: false,
                };
                self.sink.push_peer(head, level.items, &mut run.items);
            }
            OpenHead::TableRow {
                rel_start,
                head: leads,
                ..
            } => {
                let mut items = level.items;
                items.truncate(frame.room().unwrap_or(usize::MAX));
                let start = frame.base + rel_start;
                // Whether the stretch has each cell of the row.
                let whole = frame.local && end.is_some();
                let end = end.unwrap_or_else(|| reader.item_end(frame.open));
                let head = Head {
                    shown: NodeHead {
                        offset: Some(frame.index),
                        ..shown(
                            Kind::TableRow { cells: vec![] },
                            None,
                            Attributes::default(),
                            frame.local.then(|| opener(start, 0)),
                        )
                    },
                    bounds: Bounds::new(start, end.max(start)),
                    extent,
                    frame: false,
                    literal: None,
                    lead: 0,
                    whole,
                };
                // The head row is the head of its table.
                if *leads {
                    run.lead = 1;
                    run.row = Some(whole);
                }
                if whole {
                    run.span(0, usize::MAX);
                } else {
                    let from = frame.index as usize;
                    run.span(from, from + items.len());
                }
                self.sink.push_peer(head, items, &mut run.items);
            }
            OpenHead::Definition { rel_term, .. } => run.held.push(Held {
                spot: frame.open,
                index: frame.index,
                extent,
                heads: frame.local.then(|| narrow_wide(rel_term.len())),
                items: level.items,
            }),
            OpenHead::PeerDefBody { .. } => run.held.push(Held {
                spot: frame.open,
                index: frame.index,
                extent,
                heads: None,
                items: level.items,
            }),
        }
    }

    /// Hand over each `: ` that waits in the run at the end of the scope
    /// at `depth`: its definition is whole, in the stretch when `ended`.
    fn settle(&mut self, depth: usize, ended: bool) {
        let reader = self.reader;
        let Some(run) = self.levels[depth].run.as_mut() else {
            return;
        };
        let local = ended && run.whole.is_none();
        let end = run
            .fold
            .scope_from(depth, depth)
            .and_then(|scope| scope.end);
        for held in core::mem::take(&mut run.held) {
            let info = match &run.def {
                Some(def) if local => Some(DefInfo {
                    bounds: Bounds::new(
                        def.start,
                        end.map_or(def.start, |end| run.base + end).max(def.start),
                    ),
                    compact: def.compact,
                    index: held.index,
                }),
                _ => reader.definition_of(held.spot, depth),
            };
            let Some(info) = info else {
                continue;
            };
            let head = Head {
                shown: NodeHead {
                    slot: 1 + info.index,
                    ..shown(
                        Kind::Definition {
                            term: vec![],
                            bodies: vec![],
                            compact: info.compact,
                        },
                        None,
                        Attributes::default(),
                        held.heads.map(|heads| opener(info.bounds.start, heads)),
                    )
                },
                bounds: info.bounds,
                extent: held.extent,
                frame: true,
                literal: None,
                lead: held.heads.map_or(0, |heads| heads as usize),
                whole: false,
            };
            self.sink.push_peer(head, held.items, &mut run.items);
        }
        run.def = None;
    }

    /// The run at the end of the scope at `depth` takes no more peers of
    /// the stretch: its node, or its container, goes to the scope. When
    /// `ended`, it takes no more peers at all.
    #[allow(clippy::too_many_lines)]
    fn flush(&mut self, depth: usize, ended: bool) {
        self.settle(depth, ended);
        let Some(mut run) = self.levels[depth].run.take() else {
            return;
        };
        // The stretch ends in nodes of the text of the paragraph.
        if run.open > 0 {
            let tails = self.reader.tails(self.past, run.open);
            let end = run.extent.map_or(self.cursor, |extent| extent.end);
            self.sink.suspend(&mut run.items, &tails, end);
        }
        let whole = match run.whole.take() {
            Some((whole, _)) => Some(whole),
            None if ended => run.fold.scope_from(depth, depth).and_then(|scope| {
                let start = run.base + run.item.start()?;
                let end = scope.end.map_or(start, |end| run.base + end);
                Some(Whole {
                    first: run.spot,
                    item: run.item,
                    bounds: Bounds::new(start, end.max(start)),
                    scope: *scope,
                    open: false,
                    tail: None,
                    anchor: run.anchor.take(),
                })
            }),
            None => self.reader.peers(run.spot, depth).map(|(whole, _)| whole),
        };
        let Some(whole) = whole else {
            return;
        };
        let out = &mut self.levels[depth].items;
        let local = whole.first.tile >= self.first;
        let start = whole.bounds.start;
        let scope = whole.scope;
        let leaf = local && matches!(whole.item, TileItem::Node(TileNode::Leaf { .. }));
        // The columns of a table whose delimiter row is not asked: of
        // one that is a node of a tile, and of a row that has no table.
        let mut table: Option<Vec<Flow>> = None;
        // Whether its lines hold sequences that are none of it.
        let mut strips = false;
        let bare = || Kind::Table {
            columns: vec![],
            head: vec![],
            content: vec![],
        };
        let (mut kind, anchor, attributes, frame, heads) = match whole.item {
            TileItem::Node(TileNode::Block(_)) if local => {
                // A complete node: a block identifier line after it gives
                // it its identifier.
                for mut item in run.items {
                    if let Some(id) = whole.anchor.as_deref().filter(|_| scope.anchored) {
                        self.sink.name_node(&mut item, id, whole.bounds);
                    }
                    out.push(item);
                }
                return;
            }
            TileItem::Node(TileNode::AnchorLine { .. }) => {
                out.append(&mut run.items);
                return;
            }
            TileItem::Node(TileNode::Block(node)) => {
                // The node is in a tile before the stretch, which holds
                // the block identifier line after it.
                let kind = match &node.kind {
                    Kind::Callout {
                        variant, collapsed, ..
                    } => Kind::Callout {
                        variant: variant.clone(),
                        collapsed: *collapsed,
                        title: None,
                        content: vec![],
                    },
                    Kind::List {
                        flavor,
                        start,
                        delimiter,
                        tight,
                        ..
                    } => Kind::List {
                        flavor: *flavor,
                        start: *start,
                        delimiter: *delimiter,
                        tight: *tight,
                        items: vec![],
                    },
                    Kind::Table { columns, .. } => {
                        table = Some(columns.clone());
                        bare()
                    }
                    _ => return,
                };
                (kind, whole.anchor, node.attributes.clone(), false, 0)
            }
            TileItem::Open(OpenHead::Callout {
                variant,
                collapsed,
                rel_title,
                anchor,
                attributes,
                ..
            }) => {
                // A title in lines of its own ends with the attributes
                // that end its line.
                let tail = self.reader.title_tail(whole.first, depth);
                (
                    Kind::Callout {
                        variant: variant.clone(),
                        collapsed: *collapsed,
                        title: None,
                        content: vec![],
                    },
                    anchor
                        .clone()
                        .or_else(|| tail.and_then(|tail| tail.anchor.clone()))
                        .or(whole.anchor),
                    tail.map_or(attributes, |tail| &tail.attributes).clone(),
                    true,
                    rel_title.as_ref().map_or(run.lead, Vec::len),
                )
            }
            TileItem::Open(OpenHead::Directive {
                name,
                rel_label,
                anchor,
                attributes,
                ..
            }) => (
                Kind::DirectiveBlock {
                    name: name.clone(),
                    label: None,
                    content: vec![],
                },
                anchor.clone(),
                attributes.clone(),
                true,
                usize::from(rel_label.is_some()),
            ),
            TileItem::Open(OpenHead::Footnote { label, .. }) => (
                Kind::Footnote {
                    label: label.clone(),
                    content: vec![],
                },
                None,
                Attributes::default(),
                true,
                0,
            ),
            TileItem::Open(OpenHead::ListItem {
                flavor,
                start_value,
                delimiter,
                ..
            })
            | TileItem::Node(TileNode::ListItem {
                flavor,
                start_value,
                delimiter,
                ..
            }) => (
                Kind::List {
                    flavor: *flavor,
                    start: *start_value,
                    delimiter: *delimiter,
                    tight: !(scope.loose || whole.open && scope.tail_body.is_loose()),
                    items: vec![],
                },
                whole.anchor,
                Attributes::default(),
                false,
                0,
            ),
            TileItem::Open(OpenHead::Definition { .. } | OpenHead::PeerDefBody { .. })
            | TileItem::Node(TileNode::Definition(_) | TileNode::PeerDefBody { .. }) => (
                Kind::DefinitionList {
                    definitions: vec![],
                },
                None,
                Attributes::default(),
                false,
                0,
            ),
            TileItem::Node(TileNode::TableStart { .. }) => {
                (bare(), whole.anchor, Attributes::default(), false, 1)
            }
            // The head row is in more than one tile: its cells are in it.
            TileItem::Open(OpenHead::TableRow { head: true, .. }) => {
                (bare(), whole.anchor, Attributes::default(), false, 0)
            }
            TileItem::Node(TileNode::TableRow { node }) => {
                // A row with no table before it is a table of its own.
                let cells = match &node.kind {
                    Kind::TableRow { cells } => cells.len(),
                    _ => 0,
                };
                table = Some(vec![Flow::None; cells]);
                (bare(), whole.anchor, Attributes::default(), false, 0)
            }
            // The first lines tell what lines that are kept as written
            // make, but for its closing line.
            TileItem::Node(TileNode::Leaf {
                node,
                lines: LeafLines::Raw { .. },
                ..
            }) => {
                let kind = match &node.kind {
                    Kind::CodeBlock {
                        info,
                        language,
                        fenced,
                        ..
                    } => Kind::CodeBlock {
                        info: info.clone(),
                        language: language.clone(),
                        literal: String::new(),
                        fenced: *fenced,
                        closed: scope.sealed,
                    },
                    Kind::FormulaBlock { .. } => Kind::FormulaBlock {
                        literal: String::new(),
                    },
                    // HTML is a comment when what closes one closes it:
                    // its sequences are none of what it holds.
                    Kind::HtmlBlock { .. } if scope.sealed => {
                        strips = true;
                        Kind::Comment {
                            literal: String::new(),
                        }
                    }
                    Kind::HtmlBlock { .. } => Kind::HtmlBlock {
                        literal: String::new(),
                    },
                    Kind::Comment { .. } => Kind::Comment {
                        literal: String::new(),
                    },
                    Kind::Metadata { .. } => Kind::Metadata {
                        fields: Box::default(),
                    },
                    _ => return,
                };
                (kind, node.anchor.clone(), node.attributes.clone(), false, 0)
            }
            // The lines of a title are of the head of their callout.
            TileItem::Node(TileNode::Leaf {
                lines:
                    LeafLines::Text {
                        host: TextHost::Title,
                        ..
                    },
                ..
            }) => {
                let count = run.passed + run.items.len();
                self.sink.passed(run.passed);
                out.append(&mut run.items);
                self.levels[depth].heads += count;
                return;
            }
            TileItem::Node(TileNode::Leaf {
                lines: LeafLines::Text { .. },
                ..
            }) => {
                // The last lines tell what the lines make.
                let Some(tail) = whole.tail.or(run.tail) else {
                    return;
                };
                let kind = match &tail.kind {
                    Kind::Heading { level, .. } => Kind::Heading {
                        level: *level,
                        content: vec![],
                    },
                    Kind::TableCell { .. } => Kind::TableCell { content: vec![] },
                    _ => Kind::Paragraph { content: vec![] },
                };
                // An identifier on the first line of a list item, in its
                // first block, names the item.
                let lent = matches!(kind, Kind::Paragraph { .. })
                    && tail.anchor.is_some()
                    && self.reader.named(whole.first, whole.bounds.end).is_some();
                let anchor = tail.anchor.clone().filter(|_| !lent);
                (kind, anchor, tail.attributes.clone(), false, 0)
            }
            TileItem::Node(TileNode::TableRule { .. })
            | TileItem::Open(OpenHead::TableRow { head: false, .. })
            | TileItem::ItemStep { .. }
            | TileItem::Close(_) => return,
        };
        // A table shows the columns that the stretch has cells in: the
        // parts of its delimiter row that tell of them are asked.
        if let Kind::Table { columns, .. } = &mut kind {
            let (from, to) = run.columns.unwrap_or((0, 0));
            *columns = match table {
                Some(all) => all[from.min(all.len())..to.min(all.len())].to_vec(),
                None => self.reader.flows(whole.first, from, to),
            };
        }
        // The cells of a head row that is no node of the stretch are in
        // the head of the table, and the row is its head where it is one.
        // A piece after the first of a title line that is cut in pieces
        // holds the title of its callout, which is its head.
        let slot = match &kind {
            Kind::Callout { .. } => u32::from(local || heads == 0),
            Kind::DirectiveBlock { .. } => 1,
            Kind::Table { .. } => u32::from(run.row != Some(false)),
            _ => 0,
        };
        let heads = heads.max(usize::from(run.row == Some(true)));
        let fenced = matches!(
            kind,
            Kind::CodeBlock { .. } | Kind::FormulaBlock { .. } | Kind::DirectiveBlock { .. }
        );
        let all = leaf && run.ends == (true, true);
        // A row holds cells, a column each: a cell that the stretch has a
        // share of is a node of the row, whose span is that share (from
        // its pipe where the cell starts in the stretch, to its end where
        // it ends there), as a node of the text that a part is cut in is.
        let cell = matches!(kind, Kind::TableCell { .. });
        let extent = run.extent.unwrap_or(Bounds::new(self.cursor, self.cursor));
        // A node that goes on from before the stretch has the stretch from
        // its start, as a container that is open there does: what is
        // before its first item there is of it (the rest of a line of raw
        // text that a cut parts), but for the prefixes of the containers
        // around it.
        let extent = if run.ends.0 {
            extent
        } else {
            Bounds::new(extent.start.min(self.onset), extent.end)
        };
        let head = Head {
            shown: NodeHead {
                slot,
                closed: !fenced || scope.sealed,
                ..shown(
                    kind,
                    anchor,
                    attributes,
                    local.then(|| opener(start, narrow_wide(heads))),
                )
            },
            bounds: if all || !cell {
                whole.bounds
            } else {
                Bounds::new(
                    if run.ends.0 {
                        whole.bounds.start
                    } else {
                        extent.start
                    },
                    if run.ends.1 {
                        whole.bounds.end
                    } else {
                        extent.end
                    },
                )
            },
            extent,
            frame,
            literal: if strips && all {
                run.literal.map(comment_whole)
            } else {
                run.literal
            },
            lead: run.lead.max(if local { heads } else { 0 }),
            whole: all || cell,
        };
        self.sink.push_peer(head, run.items, out);
    }

    /// The stretch ended: each scope that is open, innermost first, has
    /// its run and its container handed over as far as they go. The nodes
    /// right in the document come back.
    fn finish(mut self) -> Vec<S::Item> {
        let mut open = false;
        loop {
            let depth = self.levels.len() - 1;
            // A run goes on past the stretch in the container that is
            // open at its end, or with a peer that fuses with its last.
            let more = open
                || self.levels[depth].run.as_ref().is_some_and(|run| {
                    run.fold
                        .scope_from(depth, depth)
                        .is_some_and(|scope| scope.last.can_fuse())
                });
            self.flush(depth, !more);
            let Some(level) = self.levels.pop() else {
                return vec![];
            };
            if self.levels.is_empty() {
                return level.items;
            }
            self.leave(level, None);
            open = true;
        }
    }
}

/// The definition a peer is in.
pub(crate) struct DefInfo {
    /// The definition's node.
    pub bounds: Bounds,
    pub compact: bool,
    /// The place of the peer among the `: ` of the definition.
    pub index: u32,
}

/// A definition or one more body of the one before.
enum DefSort {
    Term { start: usize, compact: bool },
    Peer,
}

/// The node that peers side by side make together: a run.
pub(crate) struct Whole<'a> {
    /// The first of them.
    pub first: Spot,
    pub item: &'a TileItem,
    /// The node.
    pub bounds: Bounds,
    /// What they sum up to.
    pub scope: ScopeStats,
    /// Whether the last of them is open where the tiles run out.
    pub open: bool,
    /// The last of them, when they are lines of a paragraph.
    pub tail: Option<&'a Node>,
    /// The identifier that a block identifier line after them gives.
    pub anchor: Option<String>,
}

/// How the peers of the scope at `depth` in a stretch whose least depth
/// is `low` sort for a definition list: none when the stretch is all in
/// one of them, and no answer when the scope ends in the stretch.
fn sorts(scope: &Peers, low: Option<usize>, depth: usize) -> Option<DefRun> {
    scope.blocks_in(low, depth)?;
    Some(
        scope
            .scope_in(low, depth)
            .map(|scope| scope.defs)
            .unwrap_or_default(),
    )
}

/// Lookups over the block tree of one snapshot.
///
/// Each one is a walk over a stretch of items whose summary fits a rule:
/// stretches of tiles that fit whole are passed by their summary, so each
/// lookup is `O(log B)`.
pub(crate) struct Reader<'a> {
    pub(crate) tree: &'a TileTree,
    /// The text of the tiles: it tells where a line ends.
    pub(crate) text: &'a TextStore,
    /// Where the document's node ends.
    pub(crate) end: usize,
}

impl<'a> Reader<'a> {
    pub(crate) fn new(tree: &'a TileTree, text: &'a TextStore, end: usize) -> Self {
        Self { tree, text, end }
    }

    /// The list item that the identifier of the paragraph whose first
    /// lines are at `first` or after the item steps there, and that ends
    /// at `end`, names: the one whose first block the paragraph is, when
    /// the identifier is on the first line of the item and the item has
    /// none of its own. The paragraph starts in the tile of the item then.
    fn named(&self, first: Spot, end: usize) -> Option<(Spot, Spot)> {
        let (base, rec) = self.tree.tile_at(first.tile)?;
        let step = |item: &TileItem| matches!(item, TileItem::ItemStep { .. });
        let lines = first.item
            + rec.rel_items[first.item..]
                .iter()
                .position(|item| !step(item))?;
        let open = rec.rel_items[..first.item]
            .iter()
            .rposition(|item| !step(item))?;
        let (
            TileItem::Open(OpenHead::ListItem {
                rel_start,
                anchor: None,
                ..
            }),
            TileItem::Node(TileNode::Leaf {
                resumed: false,
                lines:
                    LeafLines::Text {
                        host: TextHost::Leaf,
                        ..
                    },
                ..
            }),
        ) = (&rec.rel_items[open], &rec.rel_items[lines])
        else {
            return None;
        };
        let spot = |item: usize| Spot {
            tile: first.tile,
            item,
        };
        (self.text.line_end_from(base + rel_start) >= end).then_some((spot(open), spot(lines)))
    }

    /// The identifier that names the list item that `open` opened, and
    /// that is not in its tile: that of the paragraph that is its first
    /// block, on the first line of the item.
    fn name_of(&self, open: Spot) -> Option<&'a str> {
        let after = Spot {
            tile: open.tile,
            item: open.item + 1,
        };
        let (_, lines) = self.named(after, 0)?;
        let (whole, _) = self.peers(lines, self.tree.depth_at(lines))?;
        let tail = whole
            .tail
            .filter(|tail| matches!(tail.kind, Kind::Paragraph { .. }))?;
        let id = tail.anchor.as_deref()?;
        (!whole.open && self.named(after, whole.bounds.end).is_some()).then_some(id)
    }

    /// The nodes of the text of a paragraph that are open where the piece
    /// `piece` starts, the outermost first, each with its fields and
    /// nothing in it, at `start`: the piece that each starts in tells
    /// them (`O(log B)` for each).
    pub(crate) fn heads(&self, piece: usize, start: usize) -> Vec<Node> {
        let Some((before, _, _)) = self.tree.before::<Spans>(piece) else {
            return vec![];
        };
        let all = before.spans.opens as usize;
        let from = Spot {
            tile: piece,
            item: 0,
        };
        // The innermost first: the nearest piece that leaves a node open
        // holds it, and each such piece holds the outermost of those it
        // opened.
        let mut out = vec![];
        while out.len() < all {
            let found = out.len();
            let run = self
                .tree
                .run_back(from, |stats: &Spans| (stats.spans.opens as usize) <= found);
            let Some((spot, own)) = run.stop else {
                break;
            };
            let Some(left) = (own.spans.combine(run.stats.spans).opens as usize).checked_sub(found)
            else {
                break;
            };
            let Some((_, TileItem::Node(TileNode::Leaf { node, lines, .. }))) = self.item(spot)
            else {
                break;
            };
            // A bracket of citations that goes on through the piece holds
            // a key that it starts with as a citation of the group: no
            // author in the text, as the read of the group tells
            // (`fuse_cites`).
            let floor = matches!(lines, LeafLines::Text { floor: true, .. });
            // A suffix of a key on the lines before the piece has none of
            // its delimiters there: the citation is of that key, which
            // the piece before tells.
            let mute = matches!(
                lines,
                LeafLines::Text {
                    mute: (true, _),
                    ..
                }
            );
            // The last nodes of the lines, each in the one before.
            let mut chain = vec![];
            let mut list = node.inner_lines();
            while chain.len() < left {
                let Some(node) = list.and_then(|list| list.last()) else {
                    break;
                };
                let Some(mut shell) = node.shell(Bounds::new(start, start)) else {
                    break;
                };
                if floor && chain.is_empty() {
                    shell.in_group();
                }
                if mute && chain.is_empty() && shell.lone_author() {
                    if let Some(key) = self.key_before(spot.tile) {
                        shell.lend_key(key);
                    }
                }
                chain.push(shell);
                list = node.inner();
            }
            if chain.len() < left {
                break;
            }
            out.extend(chain.into_iter().rev());
        }
        out.reverse();
        out
    }

    /// The key of the citation of an author in the text that the text of
    /// the piece before `piece` ends in: the suffix of that key goes on in
    /// `piece`, which holds none of its delimiters (`O(log B)`).
    fn key_before(&self, piece: usize) -> Option<String> {
        let leaf = self.text_leaf(piece.checked_sub(1)?, true)?;
        let Kind::Cite { citations } = &leaf.node.last_cite()?.kind else {
            return None;
        };
        citations
            .iter()
            .rev()
            .find_map(|citation| match &citation.kind {
                Kind::Citation {
                    referent: Referent::Bib { key, .. },
                    ..
                } if !key.is_empty() => Some(key.clone()),
                _ => None,
            })
    }

    /// What the pieces from `piece` on hold of the `count` nodes of the
    /// text of a paragraph that are open where it starts, the innermost
    /// first: the piece that each ends in tells its fields (`O(log B)`
    /// for each).
    pub(crate) fn tails(&self, piece: usize, count: usize) -> Vec<Node> {
        let from = Spot {
            tile: piece,
            item: 0,
        };
        let mut out = vec![];
        while out.len() < count {
            let found = out.len();
            let run = self
                .tree
                .run_ahead(from, |stats: &Spans| (stats.spans.closes as usize) <= found);
            let Some((spot, own)) = run.stop else {
                break;
            };
            // The piece ends first what the pieces before it opened.
            let inner = own.spans.closes.min(run.stats.spans.opens) as usize;
            let Some(left) =
                (run.stats.spans.combine(own.spans).closes as usize).checked_sub(found)
            else {
                break;
            };
            let Some((_, TileItem::Node(TileNode::Leaf { node, .. }))) = self.item(spot) else {
                break;
            };
            // The first nodes of the lines, each in the one before.
            let mut chain = vec![];
            let mut list = node.inner_lines();
            while chain.len() < own.spans.closes as usize {
                let Some(first) = list.and_then(|list| list.first()) else {
                    break;
                };
                chain.push(first);
                list = first.lead();
            }
            let Some(end) = chain.len().checked_sub(inner) else {
                break;
            };
            let Some(start) = end.checked_sub(left) else {
                break;
            };
            out.extend(
                chain[start..end]
                    .iter()
                    .rev()
                    .filter_map(|node| node.tail_shell(Bounds::new(0, 0))),
            );
        }
        out
    }

    /// The piece that opens the node of the text of a paragraph which is
    /// open where the piece `piece` starts, at `level` of those, the
    /// innermost first: and which of the nodes that the piece leaves open
    /// it is, the outermost first (`O(log B)` for each level).
    pub(crate) fn opener(&self, piece: usize, level: usize) -> Option<(usize, usize)> {
        self.open_in(piece, level, |stats| stats.paired)
    }

    /// The piece that closes the node of the text of a paragraph which
    /// the piece `piece` leaves open, at `level` of those, the innermost
    /// first: and which of the nodes that end in the piece it is, the
    /// outermost first (`O(log B)` for each level).
    pub(crate) fn closer(&self, piece: usize, level: usize) -> Option<(usize, usize)> {
        self.close_in(piece, level, |stats| stats.paired)
    }

    /// [`Reader::opener`] of a stretch of a node: a citation of a group
    /// starts where the `;` before it is, and not where the group does.
    pub(crate) fn span_opener(&self, piece: usize, level: usize) -> Option<(usize, usize)> {
        self.open_in(piece, level, |stats| stats.spans)
    }

    /// [`Reader::closer`] of a stretch of a node: a citation of a group
    /// ends where the `;` after it is.
    pub(crate) fn span_closer(&self, piece: usize, level: usize) -> Option<(usize, usize)> {
        self.close_in(piece, level, |stats| stats.spans)
    }

    /// The piece that opens the whole of the node of the text of a
    /// paragraph which is open where the piece `piece` starts, at `level`
    /// of those by [`Spans::spans`], the innermost first. A piece that
    /// goes on in a group through lines starts and ends a stretch of it,
    /// and none of it by [`Spans::paired`]; one that holds none of the
    /// delimiters of the cite of a key before it (`mute`) starts it again
    /// there, and the `[` after the key opens it past the key. So the
    /// levels by `spans` are those by `paired` and the muted one, and two
    /// queries at most find it (`O(log B)`).
    pub(crate) fn whole_opener(&self, piece: usize, level: usize) -> Option<(usize, usize)> {
        let muted = self.muted_in(piece);
        if muted && level == 0 {
            return self.span_opener(piece, 0);
        }
        let (open, rank) = self.opener(piece, level - usize::from(muted))?;
        if rank == 0 && self.past_cite_open(open).0 {
            return self.span_opener(open, 0);
        }
        Some((open, rank))
    }

    /// The piece that closes the whole of the node of the text of a
    /// paragraph which the piece `piece` leaves open, at `level` of those
    /// by [`Spans::spans`] ([`Reader::whole_opener`]): the cite of a key
    /// that `piece` ends in goes on in the bracket that the next piece
    /// opens past it, which is the outermost that that piece leaves open
    /// where it does not end there.
    pub(crate) fn whole_closer(&self, piece: usize, level: usize) -> Option<(usize, usize)> {
        let muted = self.muted_in(piece + 1);
        if muted && level == 0 {
            let (held, opens) = self.past_cite_open(piece + 1);
            if held && opens > 0 {
                return self.closer(piece + 1, opens - 1);
            }
            return Some((piece + 1, 0));
        }
        self.closer(piece, level - usize::from(muted))
    }

    /// The lines of text of a leaf that the piece `piece` holds, where it
    /// holds such ([`LeafLines::Text`]): its last where `last`, which ends
    /// the piece, else its first, which the piece resumes.
    fn text_leaf(&self, piece: usize, last: bool) -> Option<TextLeaf<'_>> {
        let (_, rec) = self.tree.tile_at(piece)?;
        let pick = |item: &'a TileItem| match item {
            TileItem::Node(TileNode::Leaf {
                node,
                resumed,
                lines:
                    LeafLines::Text {
                        spans, floor, mute, ..
                    },
                ..
            }) => Some(TextLeaf {
                node,
                resumed: *resumed,
                spans: *spans,
                floor: *floor,
                mute: *mute,
            }),
            _ => None,
        };
        if last {
            rec.rel_items.iter().rev().find_map(pick)
        } else {
            rec.rel_items.iter().find_map(pick)
        }
    }

    /// Whether the text of the piece `piece` holds none of the delimiters
    /// of the innermost node that ends in it: the cite of a key before.
    fn muted_in(&self, piece: usize) -> bool {
        self.text_leaf(piece, false)
            .is_some_and(|leaf| leaf.resumed && leaf.mute.0)
    }

    /// Whether the piece `piece`, which holds none of the delimiters of
    /// the cite of a key before it, leaves open the bracket that it opens
    /// past that key; and how much nodes it leaves open by
    /// [`Spans::paired`], of which that bracket is the outermost.
    fn past_cite_open(&self, piece: usize) -> (bool, usize) {
        let Some(leaf) = self.text_leaf(piece, false) else {
            return (false, 0);
        };
        let opens = leaf.spans.opens - u32::from(leaf.floor) - u32::from(leaf.mute.1);
        // The bracket opens at the start of the piece, right in its text.
        let held = leaf.resumed
            && leaf.mute.0
            && leaf
                .node
                .inner_lines()
                .and_then(|nodes| nodes.last())
                .is_some_and(Node::past_cite);
        (held, opens as usize)
    }

    fn open_in(
        &self,
        piece: usize,
        level: usize,
        pick: fn(&Spans) -> Balance,
    ) -> Option<(usize, usize)> {
        let from = Spot {
            tile: piece,
            item: 0,
        };
        let mut found = 0;
        loop {
            let run = self
                .tree
                .run_back(from, |stats: &Spans| (pick(stats).opens as usize) <= found);
            let (spot, own) = run.stop?;
            let left = (pick(&own).combine(pick(&run.stats)).opens as usize).checked_sub(found)?;
            if level < found + left {
                return Some((spot.tile, left - 1 - (level - found)));
            }
            found += left.max(1);
        }
    }

    fn close_in(
        &self,
        piece: usize,
        level: usize,
        pick: fn(&Spans) -> Balance,
    ) -> Option<(usize, usize)> {
        let from = Spot {
            tile: piece + 1,
            item: 0,
        };
        let mut found = 0;
        loop {
            let run = self
                .tree
                .run_ahead(from, |stats: &Spans| (pick(stats).closes as usize) <= found);
            let (spot, own) = run.stop?;
            // The piece ends first what the pieces before it opened.
            let inner = pick(&own).closes.min(pick(&run.stats).opens) as usize;
            let left = (pick(&run.stats).combine(pick(&own)).closes as usize).checked_sub(found)?;
            if level < found + left {
                let last = (pick(&own).closes as usize).checked_sub(inner)?;
                return last
                    .checked_sub(1 + level - found)
                    .map(|rank| (spot.tile, rank));
            }
            found += left.max(1);
        }
    }

    /// The piece that opens the raw text which is open where the piece
    /// `piece` starts: raw text is in no other, so it is the last piece
    /// before that leaves raw text open (`O(log B)`).
    pub(crate) fn raw_opener(&self, piece: usize) -> Option<usize> {
        let from = Spot {
            tile: piece,
            item: 0,
        };
        let run = self
            .tree
            .run_back(from, |stats: &Spans| stats.shared.opens == 0);
        Some(run.stop?.0.tile)
    }

    /// The piece that closes the raw text which the piece `piece` leaves
    /// open: the first piece after it that closes raw text (`O(log B)`).
    pub(crate) fn raw_closer(&self, piece: usize) -> Option<usize> {
        let from = Spot {
            tile: piece + 1,
            item: 0,
        };
        let run = self
            .tree
            .run_ahead(from, |stats: &Spans| stats.shared.closes == 0);
        Some(run.stop?.0.tile)
    }

    /// The alignments of the columns `from..to` of the table whose head
    /// row starts at `first`: each piece of its delimiter row tells those
    /// of its cells, and the pieces that hold the columns are found by the
    /// cells before each (`O(log B)` for each of `O(log B)` pieces, and
    /// then the columns).
    pub(crate) fn flows(&self, first: Spot, from: usize, to: usize) -> Vec<Flow> {
        let mut out = vec![];
        let Some(start) = self
            .item(first)
            .filter(|_| from < to)
            .and_then(|(base, item)| Some(base + item.start()?))
        else {
            return out;
        };
        // The delimiter row is the line after the line of the head row.
        let rule = self.text.next_line_end(start);
        let end = self.text.next_line_end(rule);
        let (Some((head, ..)), Some((last, ..))) = (
            self.tree.tile_at_byte(rule),
            self.tree.tile_at_byte(end.max(rule + 1) - 1),
        ) else {
            return out;
        };
        let before = |piece: usize| {
            if piece > head {
                self.tree.cells_before(piece)
            } else {
                0
            }
        };
        // The last piece that has no more than `from` cells before it.
        let (mut low, mut top) = (head, last);
        while low < top {
            let middle = low + (top - low).div_ceil(2);
            if before(middle) <= from {
                low = middle;
            } else {
                top = middle - 1;
            }
        }
        let mut cells = before(low);
        for (piece, rec) in (low..=last).zip(self.tree.records(low)) {
            if cells >= to {
                break;
            }
            let told = rec
                .rel_items
                .iter()
                .enumerate()
                .find_map(|(index, item)| match item {
                    TileItem::Node(TileNode::TableRule { flows, .. }) => Some(flows),
                    TileItem::Node(TileNode::TableStart { flows, .. })
                        if (Spot {
                            tile: piece,
                            item: index,
                        }) == first =>
                    {
                        Some(flows)
                    }
                    _ => None,
                });
            let Some(told) = told else {
                break;
            };
            let skip = from.saturating_sub(cells).min(told.len());
            out.extend(told[skip..].iter().take(to - from - out.len()));
            cells += told.len();
        }
        out
    }

    /// The last lines of the title of the callout that `open` opens at
    /// `depth`, where its title is in lines of its own: they have the
    /// attributes that end its line.
    pub(crate) fn title_tail(&self, open: Spot, depth: usize) -> Option<&'a Node> {
        let first = Spot {
            tile: open.tile,
            item: open.item + 1,
        };
        match self.item(first)?.1 {
            TileItem::Node(TileNode::Leaf {
                lines:
                    LeafLines::Text {
                        host: TextHost::Title,
                        ..
                    },
                ..
            }) => self.peers(first, depth + 1)?.0.tail,
            _ => None,
        }
    }

    pub(crate) fn item(&self, spot: Spot) -> Option<(usize, &'a TileItem)> {
        let (base, rec) = self.tree.tile_at(spot.tile)?;
        rec.rel_items.get(spot.item).map(|item| (base, item))
    }

    /// The item that opened the container which is open at `depth` where
    /// `tile` starts.
    pub(crate) fn open_of(&self, tile: usize, depth: usize) -> Option<Spot> {
        let before = Spot { tile, item: 0 };
        let exit = self.tree.depth_at(before);
        let run = self.tree.run_back(before, |scope: &Depths| {
            scope.0.low_to(exit).is_some_and(|low| low > depth)
        });
        run.stop.map(|(spot, _)| spot)
    }

    /// The item that closes the container `open` opened.
    fn close_of(&self, open: Spot) -> Option<Spot> {
        let from = Spot {
            tile: open.tile,
            item: open.item + 1,
        };
        // What the container holds starts one level in.
        let run = self
            .tree
            .run_ahead(from, |scope: &Depths| scope.0.closes == 0);
        run.stop.map(|(spot, _)| spot)
    }

    /// The peer in the scope at `depth` before item `item` of `tile`,
    /// which is in that scope: a node, or what opened a container.
    fn before(&self, tile: usize, item: usize, depth: usize) -> Option<Spot> {
        let exit = self.tree.depth_at(Spot { tile, item });
        let run = self.tree.run_back(Spot { tile, item }, |scope: &Blocks| {
            scope.blocks_to(exit, depth) == Some(0)
        });
        let (found, piece) = run.stop?;
        let low = piece.balance.low_from(self.tree.depth_at(found));
        (low == Some(depth) && piece.has_peers()).then_some(found)
    }

    /// Where the list item or the row that `open` opened ends: a list item, before the blank lines that its list has
    /// after it.
    pub(crate) fn item_end(&self, open: Spot) -> usize {
        match self.close_of(open).and_then(|close| self.item(close)) {
            Some((
                stop,
                TileItem::Close(
                    CloseTail::ListItem {
                        rel_item_end: end, ..
                    }
                    | CloseTail::TableRow { rel_end: end, .. },
                ),
            )) => stop + end,
            _ => self.end,
        }
    }

    /// The run that the peer at `spot` of the scope at `depth` is a part
    /// of with the peers it fuses with, and the item after the run.
    pub(crate) fn peers(&self, spot: Spot, depth: usize) -> Option<(Whole<'a>, Spot)> {
        let past = Spot {
            tile: spot.tile,
            item: spot.item + 1,
        };
        let exit = self.tree.depth_at(past);
        let lead = self.tree.run_back(past, |scope: &Blocks| {
            scope
                .blocks_to(exit, depth)
                .is_some_and(|blocks| blocks <= 1)
        });
        let entry = self.tree.depth_at(lead.cut);
        let (first, _) = self
            .tree
            .run_ahead(lead.cut, |scope: &Blocks| {
                scope.blocks_from(entry, depth) == Some(0)
            })
            .stop?;
        // The first of the run is a peer of the scope.
        let run = self.tree.run_ahead(first, |scope: &Peers| {
            scope
                .blocks_from(depth, depth)
                .is_some_and(|blocks| blocks <= 1)
        });
        let scope = *run.stats.scope_from(depth, depth)?;
        let (base, item) = self.item(first)?;
        let start = base + item.start()?;
        let open = run.stats.balance.opens > 0;
        let end = if open {
            self.end
        } else {
            scope.end.map_or(start, |end| run.base + end)
        };
        let anchor = if scope.anchored {
            let last = self.before(run.cut.tile, run.cut.item, depth)?;
            match self.item(last)?.1 {
                TileItem::Node(TileNode::AnchorLine { id, .. }) => Some(id.clone()),
                _ => None,
            }
        } else {
            None
        };
        let tail = match item {
            TileItem::Node(TileNode::Leaf { .. }) => self
                .before(run.cut.tile, run.cut.item, depth)
                .and_then(|last| match self.item(last)?.1 {
                    TileItem::Node(TileNode::Leaf { node, .. }) => Some(node),
                    _ => None,
                }),
            _ => None,
        };
        let whole = Whole {
            first,
            item,
            tail,
            bounds: Bounds::new(start, end.max(start)),
            scope,
            open,
            anchor,
        };
        Some((whole, run.cut))
    }

    fn def_sort(&self, spot: Spot) -> Option<DefSort> {
        let (base, item) = self.item(spot)?;
        match item {
            TileItem::Node(TileNode::Definition(node)) => {
                let Kind::Definition { compact, .. } = &node.kind else {
                    return None;
                };
                Some(DefSort::Term {
                    start: base + node.span.start,
                    compact: *compact,
                })
            }
            TileItem::Open(OpenHead::Definition {
                rel_start, compact, ..
            }) => Some(DefSort::Term {
                start: base + rel_start,
                compact: *compact,
            }),
            TileItem::Node(TileNode::PeerDefBody { .. })
            | TileItem::Open(OpenHead::PeerDefBody { .. }) => Some(DefSort::Peer),
            _ => None,
        }
    }

    /// Where the last peer of the stretch `run` ends, which starts at a
    /// peer of the scope at `depth`.
    fn run_end(&self, run: &crate::session::tree::Run<Peers>, depth: usize) -> Option<usize> {
        if run.stats.balance.exit_from(depth) > depth {
            return Some(self.end);
        }
        let end = run.stats.scope_from(depth, depth)?.end?;
        Some(run.base + end)
    }

    /// The definition that the peer at `spot`, a definition or one more
    /// body of one, is in.
    pub(crate) fn definition_of(&self, spot: Spot, depth: usize) -> Option<DefInfo> {
        // The peer and the term are of the scope: a stretch that ends at
        // the one, or starts at the other, is at its depth there.
        let bodies_of = |scope: &Peers| {
            sorts(scope, scope.balance.low_to(depth), depth)
                .is_some_and(|run| run.terms == 0 && run.others == 0)
        };
        let one = |scope: &Peers| {
            sorts(scope, scope.balance.low_from(depth), depth)
                .is_some_and(|run| run.terms <= 1 && run.others == 0)
        };
        let (term, between) = match self.def_sort(spot)? {
            DefSort::Term { .. } => (spot, None),
            DefSort::Peer => {
                let run = self.tree.run_back(spot, bodies_of);
                let (term, _) = run.stop?;
                let low = run.stats.balance.low_to(depth);
                (term, Some(sorts(&run.stats, low, depth)?.bodies))
            }
        };
        let DefSort::Term { start, compact } = self.def_sort(term)? else {
            return None;
        };
        // The term has its first body with it.
        let index = between.map_or(0, |between| 1 + between);
        let end = self
            .run_end(&self.tree.run_ahead(term, one), depth)
            .map_or(start, |end| end.max(start));
        Some(DefInfo {
            bounds: Bounds::new(start, end),
            compact,
            index,
        })
    }
}

/// What a tile reads of the containers around it.
pub(crate) struct Around {
    /// The containers of the tile: each one is in the one before it.
    pub heads: Vec<Head>,
    /// The identifiers that block identifier lines after the tile give to
    /// nodes of it, each with the bounds its node then has.
    pub names: Vec<(String, Bounds)>,
    /// Where each node of the tile starts, and whether it is a block cut
    /// in pieces that the tile has each of: an identifier line is a node
    /// where no block before it takes the identifier, and the lines of a
    /// paragraph are one where no line of it is in another tile.
    pub nodes: Vec<(usize, bool)>,
    /// The fields of each such block, with where it is: they are of its
    /// last piece, and of the node that the tile has.
    pub shells: Vec<(Bounds, Node)>,
}

/// Set where the opener of each of `heads`, which are a path, ends: at
/// the first content of its container, which is the container in it, or
/// the first node that is of no head. `start` tells where a node of the
/// tile starts, by its place among them.
pub(crate) fn set_openers(heads: &mut [Head], start: impl Fn(usize) -> Option<usize>) {
    let count: u32 = heads
        .iter()
        .filter_map(|head| head.shown.opener)
        .map(|opener| opener.head_nodes)
        .sum();
    let content = start(count as usize);
    for at in 0..heads.len() {
        let Some(found) = heads[at].shown.opener else {
            continue;
        };
        let head = &heads[at];
        let next = heads
            .get(at + 1)
            .map(|other| other.extent.start)
            .or(content);
        let end = next.map_or(head.extent.end, |next| next.min(head.extent.end));
        let from = head.bounds.start;
        heads[at].shown.opener = Some(ContainerOpener {
            bounds: Bounds::new(from, end.max(from)),
            head_nodes: found.head_nodes,
        });
    }
}

/// The sink that lists the containers of a tile, and keeps of each node
/// where it starts, whether it is text, and whether it is a block cut in
/// pieces.
struct PathSink {
    /// Innermost first.
    heads: Vec<Head>,
    names: Vec<(String, Bounds)>,
    shells: Vec<(Bounds, Node)>,
    /// How much nodes of heads are in pieces that the walk passed.
    passed: usize,
}

impl ScopeSink for PathSink {
    const PASSES: bool = true;

    type Item = (usize, bool, bool);

    fn map_node(&mut self, rel: &Node, base: usize) -> Self::Item {
        (
            base + rel.span.start,
            matches!(rel.kind, Kind::Text { .. }),
            false,
        )
    }

    fn name_node(&mut self, _: &mut Self::Item, id: &str, bounds: Bounds) {
        self.names.push((id.to_string(), bounds));
    }

    fn lines(
        &mut self,
        items: &mut Vec<Self::Item>,
        open: usize,
        content: &[Node],
        seam: Seam,
        base: usize,
        _: &TextStore,
    ) {
        // The nodes right in the paragraph: what is in a node that is
        // open is none, nor is what goes on with the node before it.
        let text = |node: &Node| matches!(node.kind, Kind::Text { .. });
        let first = content.first();
        let skip = if open > seam.closes {
            content.len()
        } else if open > 0 {
            1
        } else {
            usize::from(items.last().zip(first).is_some_and(|(last, first)| {
                seam.raw.is_some() || (seam.text && last.1 && text(first))
            }))
        };
        for node in content.iter().skip(skip) {
            items.push((base + node.span.start, text(node), false));
        }
    }

    fn push_peer(&mut self, head: Head, mut items: Vec<Self::Item>, out: &mut Vec<Self::Item>) {
        if head.whole {
            // A cell is a node of its row, and no shell of a path.
            out.push((head.bounds.start, false, true));
            if !matches!(head.shown.shell.kind, Kind::TableCell { .. }) {
                self.shells.push((head.bounds, head.shown.shell));
            }
        } else {
            self.heads.push(head);
            out.append(&mut items);
        }
    }

    fn tail_text(items: &[Self::Item]) -> bool {
        items.last().is_some_and(|item| item.1)
    }

    fn set_tail_text(items: &mut [Self::Item], text: bool) {
        if let Some(last) = items.last_mut() {
            last.1 = text;
        }
    }

    fn passed(&mut self, count: usize) {
        self.passed += count;
    }
}

impl Reader<'_> {
    /// The pieces of `tile`.
    pub(crate) fn pieces(&self, tile: usize) -> Option<Range<usize>> {
        self.tree.tile_pieces(tile)
    }

    /// The pieces of `tile` that `bounds`, which are in it, have bytes of,
    /// and the piece at their start when they have none.
    pub(crate) fn pieces_in(&self, tile: usize, bounds: Bounds) -> Option<Range<usize>> {
        let all = self.tree.tile_pieces(tile)?;
        let (from, _) = self.tree.tile_at(all.start)?;
        let (last, rec) = self.tree.tile_at(all.end - 1)?;
        let to = last + rec.tile_bytes;
        if bounds.start < from || bounds.end < bounds.start || to < bounds.end {
            return None;
        }
        let (first, _, _) = self.tree.tile_at_byte(bounds.start.min(to - 1))?;
        let (last, _, _) = self
            .tree
            .tile_at_byte((bounds.end.max(bounds.start + 1) - 1).min(to - 1))?;
        Some(first..last + 1)
    }

    /// What the stretch `pieces` of a tile reads of the containers around
    /// it: no node is made.
    pub(crate) fn around(&self, pieces: Range<usize>) -> Around {
        let mut sink = PathSink {
            heads: vec![],
            names: vec![],
            shells: vec![],
            passed: 0,
        };
        let content = ScopeDriver::run(self, pieces, &mut sink);
        let PathSink {
            mut heads,
            names,
            mut shells,
            passed,
        } = sink;
        // A block is listed after the blocks that it holds: in the order
        // of the text, each is found by where it starts.
        shells.sort_by_key(|(bounds, _)| bounds.start);
        heads.reverse();
        let nodes: Vec<(usize, bool)> = content
            .into_iter()
            .map(|(start, _, cut)| (start, cut))
            .collect();
        // The nodes of heads that were passed are counted, and are none of
        // `nodes`.
        set_openers(&mut heads, |at| {
            nodes.get(at.checked_sub(passed)?).map(|(start, _)| *start)
        });
        Around {
            heads,
            names,
            nodes,
            shells,
        }
    }
}

/// The lines of text of a leaf that a piece holds ([`LeafLines::Text`]):
/// the leaf, whether the piece resumes it, and how the nodes of its text
/// end and are left open.
#[derive(Clone, Copy)]
struct TextLeaf<'a> {
    node: &'a Node,
    resumed: bool,
    spans: Balance,
    floor: bool,
    mute: (bool, bool),
}
