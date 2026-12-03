//! Read-only derivations from one [`Snapshot`][crate::session::Snapshot]: text, tokens and per-tile nodes.
//!
//! Nothing here is stored. Every function is a pure projection of the text,
//! block tree and relation index of one snapshot: it mutates nothing, keeps
//! no cache, never reaches the transaction driver, and runs no parse rule, so
//! it leaves every parse counter untouched.

use crate::ast::{Attributes, Bounds, Delimiter, Flavor, Flow, Kind, Node, Status};
use crate::event::{Event, Kind as Step, Name, Sort};
use crate::session::text::{TextChunks, TextStore};
use crate::session::tree::{
    clone_shifted, BlockRecord, BlockTree, CloseTail, OpenHead, OuterListSpan, TileItem, TileNode,
};
use crate::session::{SessionError, Unit};

/// Borrowed, read-only access to the text of one snapshot, with every unit
/// conversion (UTF-8 bytes, UTF-16 code units, lines).
///
/// Offsets passed in and returned are UTF-8 bytes unless a [`Unit`] says
/// otherwise; line numbers are 0-based (`0..line_count()`).
#[derive(Clone, Copy, Debug)]
pub struct SourceText<'a> {
    store: &'a TextStore,
}

impl<'a> SourceText<'a> {
    pub(crate) fn new(store: &'a TextStore) -> Self {
        Self { store }
    }

    /// Total length in `unit` (`O(1)`).
    pub fn len(&self, unit: Unit) -> usize {
        self.store.len(unit)
    }

    /// True when the text has no bytes.
    pub fn is_vacant(&self) -> bool {
        self.store.is_vacant()
    }

    /// Count of lines (`O(1)`), at least `1`: one more than the line endings.
    pub fn line_count(&self) -> usize {
        self.store.line_count()
    }

    /// Borrow `bounds` as UTF-8 chunks without copying.
    ///
    /// # Errors
    ///
    /// Returns [`SessionError::OutOfBounds`] or [`SessionError::NotCharBorder`] if invalid.
    pub fn chunks(&self, bounds: Bounds) -> Result<TextChunks<'a>, SessionError> {
        self.store.chunks(bounds)
    }

    /// Copy `bounds` into a `String`.
    ///
    /// # Errors
    ///
    /// Returns [`SessionError::OutOfBounds`] or [`SessionError::NotCharBorder`] if invalid.
    pub fn slice(&self, bounds: Bounds) -> Result<String, SessionError> {
        let mut out = String::with_capacity(bounds.end.saturating_sub(bounds.start));
        for chunk in self.store.chunks(bounds)? {
            out.push_str(chunk);
        }
        Ok(out)
    }

    /// The 0-based line that holds `byte` (`O(log n)`).
    ///
    /// # Errors
    ///
    /// Returns [`SessionError::OutOfBounds`] or [`SessionError::NotCharBorder`] if invalid.
    pub fn line_at(&self, byte: usize) -> Result<usize, SessionError> {
        self.store.line_at(byte)
    }

    /// The byte offset where 0-based `line` starts (`O(log n)`).
    ///
    /// # Errors
    ///
    /// Returns [`SessionError::OutOfBounds`] when `line >= self.line_count()`.
    pub fn line_start(&self, line: usize) -> Result<usize, SessionError> {
        self.store.line_start(line)
    }

    /// Convert a byte offset to an offset in `unit` (`O(log n)`).
    ///
    /// # Errors
    ///
    /// Returns [`SessionError::OutOfBounds`] or [`SessionError::NotCharBorder`] if invalid.
    pub fn to_unit(&self, byte: usize, unit: Unit) -> Result<usize, SessionError> {
        self.store.to_unit(byte, unit)
    }

    /// Convert an offset in `unit` to a byte offset (`O(log n)`).
    ///
    /// # Errors
    ///
    /// Returns [`SessionError::OutOfBounds`] or [`SessionError::NotCharBorder`] if invalid.
    pub fn to_byte(&self, offset: usize, unit: Unit) -> Result<usize, SessionError> {
        self.store.to_byte(offset, unit)
    }

    /// Convert byte `bounds` to bounds in `unit` (`O(log n)`).
    ///
    /// # Errors
    ///
    /// Returns [`SessionError::OutOfBounds`] or [`SessionError::NotCharBorder`] if invalid.
    pub fn bounds_in(&self, bounds: Bounds, unit: Unit) -> Result<Bounds, SessionError> {
        Ok(Bounds::new(
            self.store.to_unit(bounds.start, unit)?,
            self.store.to_unit(bounds.end, unit)?,
        ))
    }
}


/// One run of source bytes of a tile and what it is to its node.
///
/// The tokens of a tile are in source order and partition the tile.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Token {
    /// Absolute UTF-8 bytes.
    pub bounds: Bounds,
    pub class: Class,
    pub owner: TokenOwner,
}

/// What the bytes of a [`Token`] are.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Class {
    /// Text the node presents.
    Content,
    /// Syntax the node hides or styles.
    Delimiter(Mark),
    /// What continues a container on a line: `>`, a list marker, container
    /// indentation.
    Prefix,
    /// Whitespace that means nothing, line endings, blank lines.
    Space,
    /// Marker bytes that were refused.
    Literal,
}

/// A delimiter: its side, whether it formed its construct, and its partner.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Mark {
    pub role: MarkRole,
    pub state: MarkState,
    pub partner: Option<Partner>,
}

/// The side of a delimiter in its construct.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MarkRole {
    Open,
    Close,
    /// Between the two, as `](` of a link.
    Inner,
}

/// Whether a delimiter formed its construct.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MarkState {
    /// It formed its construct.
    Paired,
    /// It could open, and its host (for a block: the document) ended before
    /// a byte refused it.
    Unclosed,
    /// It could close or open, and nothing was left for it to pair with.
    Unmatched,
    /// Its brackets are balanced, and no resource or definition is there.
    Unresolved,
}

/// The delimiter on the other side of a construct.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Partner {
    /// The index of the other delimiter among the tokens of this tile.
    Local(u32),
    /// The other fence of the container at this index of
    /// [`TileNodes::path`], in another tile:
    /// [`Snapshot::partner_of`][crate::session::Snapshot::partner_of] finds
    /// it.
    Container(u16),
}

/// What a [`Token`] is part of.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TokenOwner {
    /// The node at this pre-order ordinal of the forest
    /// [`TileNodes::nodes`].
    Node(u32),
    /// The container at this index of [`TileNodes::path`]: its prefixes,
    /// its fences, its attached `#id#`.
    Container(u16),
    /// Bytes outside each node and container: blank lines between blocks,
    /// whitespace before the first or after the last block.
    Tile,
}

/// What one tile adds to the document.
#[derive(Clone, Debug, PartialEq)]
pub struct TileNodes {
    /// The tile, in absolute UTF-8 bytes.
    pub bounds: Bounds,
    /// The containers that hold nodes of this tile and reach past it, or
    /// that this tile is a share of: each one after the one it is in
    /// ([`ContainerHead::outer`]), outermost first.
    pub path: Vec<ContainerHead>,
    /// The complete nodes of this tile, in source order, with absolute
    /// spans.
    pub nodes: Vec<Node>,
    /// For each node of `nodes`, the index in `path` of the container it is
    /// in, when it is in one.
    pub roots: Vec<Option<u16>>,
    /// The share this tile holds of a fenced block.
    pub piece: Option<LeafPiece>,
}

/// The lines one tile holds of a fenced code or formula block.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LeafPiece {
    /// Those lines, in absolute UTF-8 bytes.
    pub bounds: Bounds,
    /// Those lines without container prefixes and fence indentation.
    pub literal: String,
}

/// A container that reaches past one tile, as that tile sees it.
#[derive(Clone, Debug, PartialEq)]
pub struct ContainerHead {
    /// The fields of the container's node that are not nodes.
    pub props: ContainerProps,
    /// The anchor of the container's node.
    pub anchor: Option<String>,
    /// The attributes of the container's node.
    pub attributes: Attributes,
    /// Present in the tile the container starts in.
    pub opener: Option<ContainerOpener>,
    /// The index in [`TileNodes::path`] of the container this one is in.
    pub outer: Option<u16>,
}

/// The start of a container, in the tile that holds it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ContainerOpener {
    /// From the start of the container to its first content in the tile.
    pub bounds: Bounds,
    /// How much of the first of this container's nodes in
    /// [`TileNodes::nodes`] are its title, label, term or head, not its
    /// content.
    pub head_nodes: u32,
}

/// The fields of a container's node that are not nodes.
#[derive(Clone, Debug, PartialEq)]
pub enum ContainerProps {
    Callout {
        variant: Option<String>,
        collapsed: Option<bool>,
    },
    List {
        flavor: Flavor,
        start: Option<u64>,
        delimiter: Option<Delimiter>,
        tight: bool,
    },
    ListItem {
        status: Option<Status>,
    },
    Table {
        columns: Vec<Flow>,
    },
    CodeBlock {
        info: Option<String>,
        language: Option<String>,
        fenced: bool,
        closed: bool,
    },
    FormulaBlock,
    Footnote {
        label: Option<String>,
    },
    Directive {
        name: String,
    },
    DefinitionList,
    /// One `: ` of a definition: `body_index` is its place among them.
    Definition {
        compact: bool,
        body_index: u32,
    },
}

/// An item of a tile.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct Spot {
    tile: usize,
    item: usize,
}

/// A container head and what the reader keeps of it.
struct Head {
    head: ContainerHead,
    /// The whole container.
    bounds: Bounds,
    /// Its share of the tile.
    extent: Bounds,
    /// Whether it is a container with a prefix of its own on each line.
    frame: bool,
    /// Where its prefixes can be: its share of the tile, and what is
    /// between that and the next content.
    reach: Bounds,
    /// Whether a fence closes it.
    sealed: bool,
}

/// The nodes and containers of one tile.
pub(crate) struct Plan {
    bounds: Bounds,
    heads: Vec<Head>,
    nodes: Vec<Node>,
    roots: Vec<Option<u16>>,
    piece: Option<LeafPiece>,
}

impl Plan {
    /// The public form.
    pub(crate) fn into_nodes(self) -> TileNodes {
        TileNodes {
            bounds: self.bounds,
            path: self.heads.into_iter().map(|head| head.head).collect(),
            nodes: self.nodes,
            roots: self.roots,
            piece: self.piece,
        }
    }

    /// The whole of the container at `index`.
    pub(crate) fn container(&self, index: usize) -> Option<Bounds> {
        self.heads.get(index).map(|head| head.bounds)
    }
}

/// What groups peers into one node of their scope.
#[derive(Clone, Copy)]
enum Group {
    List(u8, u16),
    Definitions(u16),
    Table(u16),
    Code(u16),
}

/// One open container of the walk over a tile's items.
#[derive(Default)]
struct Scope {
    /// The head of its container.
    frame: Option<u16>,
    group: Option<Group>,
    /// The head of its last peer, when that peer is a head.
    last: Option<u16>,
}

/// The definition a peer is in.
struct DefInfo {
    /// The definition's node.
    bounds: Bounds,
    compact: bool,
    /// The place of the peer's first body among the definition's.
    index: u32,
    /// The definition list's node.
    list: Bounds,
    /// Whether the definition is the first of its list.
    first: bool,
}

/// A definition or one more body of the one before.
enum DefSort {
    Term {
        start: usize,
        compact: bool,
        bodies: u32,
    },
    Peer,
}

fn narrow(index: usize) -> u16 {
    u16::try_from(index).unwrap_or(u16::MAX)
}

fn narrow_wide(index: usize) -> u32 {
    u32::try_from(index).unwrap_or(u32::MAX)
}

fn entry_depth(rec: &BlockRecord) -> usize {
    rec.entry_state.containers.len()
}

/// Lookups over the block tree of one snapshot.
pub(crate) struct Reader<'a> {
    tree: &'a BlockTree,
    /// Where the document's node ends.
    end: usize,
}

impl<'a> Reader<'a> {
    pub(crate) fn new(tree: &'a BlockTree, end: usize) -> Self {
        Self { tree, end }
    }

    fn item(&self, spot: Spot) -> Option<(usize, &'a TileItem)> {
        let (base, rec) = self.tree.tile_at(spot.tile)?;
        rec.rel_items.get(spot.item).map(|item| (base, item))
    }

    /// The item that opened the container which is open at `depth` where
    /// `tile` starts.
    fn open_of(&self, tile: usize, depth: usize) -> Option<Spot> {
        let from = self.tree.last_tile_below(tile, depth)?;
        let (_, rec) = self.tree.tile_at(from)?;
        let mut level = entry_depth(rec);
        let mut found = None;
        for (index, item) in rec.rel_items.iter().enumerate() {
            match item {
                TileItem::Open(_) => {
                    if level == depth {
                        found = Some(index);
                    }
                    level += 1;
                }
                TileItem::Close(_) => level = level.saturating_sub(1),
                TileItem::Node(_) | TileItem::ItemStep { .. } => {}
            }
        }
        found.map(|item| Spot { tile: from, item })
    }

    /// The item that closes the container `open` opened in the scope at
    /// `depth`.
    fn close_of(&self, open: Spot, depth: usize) -> Option<Spot> {
        let (_, rec) = self.tree.tile_at(open.tile)?;
        let mut level = depth + 1;
        for (index, item) in rec.rel_items.iter().enumerate().skip(open.item + 1) {
            match item {
                TileItem::Open(_) => level += 1,
                TileItem::Close(_) => {
                    level = level.saturating_sub(1);
                    if level == depth {
                        return Some(Spot {
                            tile: open.tile,
                            item: index,
                        });
                    }
                }
                TileItem::Node(_) | TileItem::ItemStep { .. } => {}
            }
        }
        let tile = self.tree.first_tile_below(open.tile + 1, depth)?;
        let (_, rec) = self.tree.tile_at(tile)?;
        let mut level = entry_depth(rec);
        for (index, item) in rec.rel_items.iter().enumerate() {
            match item {
                TileItem::Open(_) => level += 1,
                TileItem::Close(_) => {
                    level = level.saturating_sub(1);
                    if level == depth {
                        return Some(Spot { tile, item: index });
                    }
                }
                TileItem::Node(_) | TileItem::ItemStep { .. } => {}
            }
        }
        None
    }

    /// The last item of the peer at `spot`: the node itself, or what closes
    /// the container.
    fn tail_of(&self, spot: Spot, depth: usize) -> Option<Spot> {
        match self.item(spot)?.1 {
            TileItem::Open(_) => self.close_of(spot, depth),
            _ => Some(spot),
        }
    }

    /// The next peer in the scope at `depth` after the item at `spot`,
    /// which is the last one of a peer.
    fn after(&self, spot: Spot, depth: usize) -> Option<Spot> {
        let (mut tile, mut from) = (spot.tile, spot.item + 1);
        loop {
            let (_, rec) = self.tree.tile_at(tile)?;
            if from == 0 && entry_depth(rec) != depth {
                return None;
            }
            for (index, item) in rec.rel_items.iter().enumerate().skip(from) {
                match item {
                    TileItem::ItemStep { .. } => {}
                    TileItem::Close(_) => return None,
                    TileItem::Open(_) | TileItem::Node(_) => {
                        return Some(Spot { tile, item: index })
                    }
                }
            }
            tile += 1;
            from = 0;
        }
    }

    /// The peer in the scope at `depth` before item `item` of `tile`,
    /// which is in that scope: a node, or what opened a container.
    fn before(&self, tile: usize, item: usize, depth: usize) -> Option<Spot> {
        let (mut tile, mut limit) = (tile, item);
        loop {
            let (_, rec) = self.tree.tile_at(tile)?;
            let entry = entry_depth(rec);
            let mut level = entry;
            let mut last = None;
            let mut fresh = false;
            for (index, item) in rec.rel_items.iter().enumerate().take(limit) {
                match item {
                    TileItem::Open(_) => {
                        if level == depth {
                            last = Some(index);
                        } else if level + 1 == depth {
                            last = None;
                            fresh = true;
                        }
                        level += 1;
                    }
                    TileItem::Close(_) => {
                        level = level.saturating_sub(1);
                        if level < depth {
                            last = None;
                            fresh = false;
                        }
                    }
                    TileItem::Node(_) => {
                        if level == depth {
                            last = Some(index);
                        }
                    }
                    TileItem::ItemStep { .. } => {}
                }
            }
            if let Some(item) = last {
                return Some(Spot { tile, item });
            }
            if fresh {
                return None;
            }
            if entry > depth {
                return self.open_of(tile, depth);
            }
            if entry < depth || tile == 0 {
                return None;
            }
            tile -= 1;
            limit = usize::MAX;
        }
    }

    /// The peer that the block identifier line at `spot` gives its
    /// identifier to: a list, callout or table with no anchor right before
    /// it, after a blank line.
    fn attaches(&self, spot: Spot, depth: usize) -> Option<Spot> {
        let (_, rec) = self.tree.tile_at(spot.tile)?;
        let TileItem::Node(TileNode::AnchorLine {
            quotes_before,
            local_blank_before,
            ..
        }) = rec.rel_items.get(spot.item)?
        else {
            return None;
        };
        let blank = local_blank_before.unwrap_or_else(|| {
            spot.tile > 0
                && self
                    .tree
                    .tile_at(spot.tile - 1)
                    .and_then(|(_, last)| last.tail_blank_quotes)
                    .is_some_and(|quotes| quotes <= *quotes_before)
        });
        if !blank {
            return None;
        }
        let peer = self.before(spot.tile, spot.item, depth)?;
        let fits = match self.item(peer)?.1 {
            TileItem::Node(TileNode::Block(node)) => {
                node.anchor.is_none()
                    && matches!(
                        node.kind,
                        Kind::List { .. } | Kind::Callout { .. } | Kind::Table { .. }
                    )
            }
            TileItem::Node(
                TileNode::ListItem { .. } | TileNode::TableStart { .. } | TileNode::TableRow { .. },
            )
            | TileItem::Open(OpenHead::ListItem { .. }) => true,
            TileItem::Open(OpenHead::Callout { anchor, .. }) => anchor.is_none(),
            _ => false,
        };
        fits.then_some(peer)
    }

    /// The identifier, and its end, of a block identifier line that comes
    /// after the peer whose last item is at `spot` and attaches to it.
    fn tail_anchor(&self, spot: Spot, depth: usize) -> Option<(String, usize)> {
        let next = self.after(spot, depth)?;
        let (base, item) = self.item(next)?;
        let TileItem::Node(TileNode::AnchorLine {
            rel_id_span, id, ..
        }) = item
        else {
            return None;
        };
        self.attaches(next, depth)?;
        Some((id.clone(), base + rel_id_span.end))
    }

    /// Where the node ends that the peer at `spot` is the last part of in
    /// its scope: for a list item, its list.
    fn end_of(&self, spot: Spot, depth: usize) -> usize {
        let (mut spot, mut depth, mut floor) = (spot, depth, 0);
        loop {
            let Some((base, item)) = self.item(spot) else {
                return floor;
            };
            let open = match item {
                TileItem::ItemStep { .. } | TileItem::Close(_) => return floor,
                TileItem::Node(node) => {
                    let end = match node {
                        TileNode::Block(node)
                        | TileNode::Definition(node)
                        | TileNode::TableRow { node } => node.span.end,
                        TileNode::ListItem {
                            node, rel_list_end, ..
                        } => node.span.end.max(*rel_list_end),
                        TileNode::PeerDefBody { rel_end, content } => {
                            content.last().map_or(*rel_end, Node::end).max(*rel_end)
                        }
                        TileNode::TableStart { rel_span, rows, .. } => {
                            rows.last().map_or(rel_span.end, Node::end).max(rel_span.end)
                        }
                        TileNode::CodeFencedStart { rel_span, .. } => rel_span.end,
                        TileNode::CodeFencedPiece { rel_end, .. } => rel_end.unwrap_or(0),
                        TileNode::AnchorLine {
                            rel_id_span,
                            rel_line_span,
                            ..
                        } => {
                            if self.attaches(spot, depth).is_some() {
                                rel_id_span.end
                            } else {
                                rel_line_span.end
                            }
                        }
                    };
                    return floor.max(base + end);
                }
                TileItem::Open(open) => open,
            };
            let Some(close) = self.close_of(spot, depth) else {
                return floor.max(self.end);
            };
            let Some((stop, TileItem::Close(tail))) = self.item(close) else {
                return floor;
            };
            let rest = match (open, tail) {
                (OpenHead::Callout { .. }, CloseTail::Callout { rel_end })
                | (OpenHead::Directive { .. }, CloseTail::Directive { rel_end })
                | (OpenHead::Footnote { .. }, CloseTail::Footnote { rel_end }) => {
                    return floor.max(stop + rel_end)
                }
                (
                    OpenHead::ListItem { rel_start, .. },
                    CloseTail::ListItem {
                        rel_item_end,
                        rel_list_end,
                        ..
                    },
                ) => {
                    return floor
                        .max(base + rel_start)
                        .max(stop + rel_item_end.max(rel_list_end))
                }
                (
                    OpenHead::Definition {
                        rel_start,
                        rel_min_end,
                        ..
                    },
                    CloseTail::DefBody { rel_end },
                ) => {
                    floor = floor.max(base + rel_start).max(base + rel_min_end);
                    stop + rel_end
                }
                (OpenHead::PeerDefBody { rel_min_end }, CloseTail::DefBody { rel_end }) => {
                    floor = floor.max(base + rel_min_end);
                    stop + rel_end
                }
                _ => return floor,
            };
            // A definition's body ends where its last node does.
            match self.before(close.tile, close.item, depth + 1) {
                Some(last) => {
                    spot = last;
                    depth += 1;
                }
                None => return floor.max(rest),
            }
        }
    }

    fn def_sort(&self, spot: Spot) -> Option<DefSort> {
        let (base, item) = self.item(spot)?;
        match item {
            TileItem::Node(TileNode::Definition(node)) => {
                let Kind::Definition {
                    bodies, compact, ..
                } = &node.kind
                else {
                    return None;
                };
                Some(DefSort::Term {
                    start: base + node.span.start,
                    compact: *compact,
                    bodies: narrow_wide(bodies.len()),
                })
            }
            TileItem::Open(OpenHead::Definition {
                rel_start,
                compact,
                prior_items,
                ..
            }) => Some(DefSort::Term {
                start: base + rel_start,
                compact: *compact,
                bodies: narrow_wide(prior_items.len() + 1),
            }),
            TileItem::Node(TileNode::PeerDefBody { .. })
            | TileItem::Open(OpenHead::PeerDefBody { .. }) => Some(DefSort::Peer),
            _ => None,
        }
    }

    /// The definition that the peer at `spot`, a definition or one more
    /// body of one, is in. Walks the peers of its definition list.
    fn definition_of(&self, spot: Spot, depth: usize) -> Option<DefInfo> {
        let mut term = spot;
        let mut extra = 0u32;
        let (start, compact, bodies) = loop {
            match self.def_sort(term)? {
                DefSort::Term {
                    start,
                    compact,
                    bodies,
                } => break (start, compact, bodies),
                DefSort::Peer => {
                    extra += 1;
                    term = self.before(term.tile, term.item, depth)?;
                }
            }
        };
        let index = if extra == 0 { 0 } else { bodies + extra - 1 };
        let mut first = start;
        let mut at = term;
        while let Some(last) = self.before(at.tile, at.item, depth) {
            match self.def_sort(last) {
                Some(DefSort::Term { start, .. }) => first = start,
                Some(DefSort::Peer) => {}
                None => break,
            }
            at = last;
        }
        let mut end = self.end_of(term, depth).max(start);
        let mut whole = end;
        let mut own = true;
        let mut at = term;
        while let Some(next) = self
            .tail_of(at, depth)
            .and_then(|tail| self.after(tail, depth))
        {
            match self.def_sort(next) {
                Some(DefSort::Peer) => {
                    let stop = self.end_of(next, depth);
                    if own {
                        end = end.max(stop);
                    }
                    whole = whole.max(stop);
                }
                Some(DefSort::Term { .. }) => {
                    own = false;
                    whole = self.end_of(next, depth);
                }
                None => break,
            }
            at = next;
        }
        Some(DefInfo {
            bounds: Bounds::new(start, end),
            compact,
            index,
            list: Bounds::new(first, whole.max(first)),
            first: first == start,
        })
    }

    /// The identifier of the block identifier line of the scope at `depth`
    /// that ends at `end` and attaches to what is before it.
    fn anchor_at(&self, end: usize, depth: usize) -> Option<String> {
        let (tile, base, rec) = self.tree.tile_at_byte(end.checked_sub(1)?)?;
        let mut level = entry_depth(rec);
        for (index, item) in rec.rel_items.iter().enumerate() {
            match item {
                TileItem::Open(_) => level += 1,
                TileItem::Close(_) => level = level.saturating_sub(1),
                TileItem::Node(TileNode::AnchorLine {
                    rel_id_span, id, ..
                }) if level == depth && base + rel_id_span.end == end => {
                    let spot = Spot { tile, item: index };
                    return self.attaches(spot, depth).map(|_| id.clone());
                }
                TileItem::Node(_) | TileItem::ItemStep { .. } => {}
            }
        }
        None
    }

    /// The fields and anchor of the list `span`.
    fn list_head(
        &self,
        span: &OuterListSpan,
        depth: usize,
        marker: u8,
    ) -> Option<(ContainerProps, Option<String>)> {
        let (_, rec) = self.tree.tile_at(span.start_tile)?;
        let mut level = entry_depth(rec);
        let mut found = None;
        for (index, item) in rec.rel_items.iter().enumerate() {
            let fits = index >= span.start_item && level == depth && found.is_none();
            match item {
                TileItem::Open(open) => {
                    if let OpenHead::ListItem {
                        marker: other,
                        flavor,
                        start_value,
                        delimiter,
                        ..
                    } = open
                    {
                        if fits && *other == marker {
                            found = Some((*flavor, *start_value, *delimiter));
                        }
                    }
                    level += 1;
                }
                TileItem::Close(_) => level = level.saturating_sub(1),
                TileItem::Node(TileNode::ListItem {
                    marker: other,
                    flavor,
                    start_value,
                    delimiter,
                    ..
                }) => {
                    if fits && *other == marker {
                        found = Some((*flavor, *start_value, *delimiter));
                    }
                }
                TileItem::Node(_) | TileItem::ItemStep { .. } => {}
            }
        }
        let (flavor, start, delimiter) = found?;
        Some((
            ContainerProps::List {
                flavor,
                start,
                delimiter,
                tight: span.tight,
            },
            self.anchor_at(span.span.end, depth),
        ))
    }

    /// The columns and node bounds of the table that holds rows of `tile`
    /// in the scope at `depth`.
    fn table_at(&self, tile: usize, depth: usize) -> Option<(Vec<Flow>, Bounds)> {
        let (base, rec) = self.tree.tile_at(tile)?;
        if rec.enters_table() || rec.leaves_table() {
            let (_, _, columns) = self.tree.table_head_at(tile)?;
            let (_, _, _, bounds) = self.tree.outer_table_span(tile)?;
            return Some((columns.to_vec(), bounds));
        }
        let mut level = entry_depth(rec);
        let mut found = None;
        for item in rec.rel_items.iter() {
            match item {
                TileItem::Open(_) => level += 1,
                TileItem::Close(_) => level = level.saturating_sub(1),
                TileItem::Node(TileNode::TableStart {
                    rel_span,
                    columns,
                    rows,
                    ..
                }) if level == depth => {
                    let end = rows.last().map_or(rel_span.end, Node::end).max(rel_span.end);
                    found = Some((
                        columns.clone(),
                        Bounds::new(base + rel_span.start, base + end),
                    ));
                }
                TileItem::Node(_) | TileItem::ItemStep { .. } => {}
            }
        }
        found
    }

    /// The fields, anchor, attributes and node bounds of the fenced block
    /// that is open where `tile` starts or ends, and whether a fence closes
    /// it.
    fn code_at(
        &self,
        tile: usize,
    ) -> Option<(ContainerProps, Option<String>, Attributes, Bounds, bool)> {
        let (_, first, last, bounds) = self.tree.outer_code_span(tile)?;
        let (_, rec) = self.tree.tile_at(first)?;
        let start = rec.rel_items.iter().rev().find_map(|item| match item {
            TileItem::Node(TileNode::CodeFencedStart {
                info,
                language,
                is_formula,
                finishes: false,
                anchor,
                attributes,
                ..
            }) => Some((info, language, *is_formula, anchor, attributes)),
            _ => None,
        })?;
        let (_, rec) = self.tree.tile_at(last)?;
        let closed = last != first
            && rec.rel_items.iter().any(|item| {
                matches!(
                    item,
                    TileItem::Node(TileNode::CodeFencedPiece {
                        finishes: true,
                        fence_closed: true,
                        ..
                    })
                )
            });
        let (info, language, formula, anchor, attributes) = start;
        Some(if formula {
            (
                ContainerProps::FormulaBlock,
                None,
                Attributes::default(),
                bounds,
                closed,
            )
        } else {
            (
                ContainerProps::CodeBlock {
                    info: info.clone(),
                    language: language.clone(),
                    fenced: true,
                    closed,
                },
                anchor.clone(),
                attributes.clone(),
                bounds,
                closed,
            )
        })
    }

    /// Whether a fence of its own closes the directive that `open` opened.
    fn sealed(&self, open: Spot, depth: usize) -> bool {
        let Some(close) = self.close_of(open, depth) else {
            return false;
        };
        let Some((_, rec)) = self.tree.tile_at(close.tile) else {
            return false;
        };
        let Some(TileItem::Close(CloseTail::Directive { rel_end })) =
            rec.rel_items.get(close.item)
        else {
            return false;
        };
        let events = &rec.block_events;
        let mut index = events.len();
        while index > 0 {
            index -= 1;
            let event = &events[index];
            if event.kind == Step::Exit
                && event.name == Name::DirectiveContainerFence
                && event.point.index == *rel_end
            {
                // The fence that opens has a name, the one that closes none.
                let mut inner = index;
                while inner > 0 {
                    inner -= 1;
                    match events[inner].name {
                        Name::DirectiveContainerFence => return true,
                        Name::DirectiveNameText => return false,
                        _ => {}
                    }
                }
            }
        }
        false
    }

    /// The fields, anchor, attributes and node bounds of the callout, list
    /// item, directive or footnote that `open` opened in the scope at
    /// `depth`.
    fn frame(
        &self,
        open: Spot,
        depth: usize,
    ) -> Option<(ContainerProps, Option<String>, Attributes, Bounds)> {
        let (base, item) = self.item(open)?;
        let TileItem::Open(head) = item else {
            return None;
        };
        Some(match head {
            OpenHead::Callout {
                rel_start,
                variant,
                collapsed,
                anchor,
                attributes,
                ..
            } => {
                let start = base + rel_start;
                let mut end = self.end_of(open, depth);
                let mut anchor = anchor.clone();
                if anchor.is_none() {
                    if let Some((id, stop)) = self
                        .close_of(open, depth)
                        .and_then(|close| self.tail_anchor(close, depth))
                    {
                        anchor = Some(id);
                        end = stop;
                    }
                }
                (
                    ContainerProps::Callout {
                        variant: variant.clone(),
                        collapsed: *collapsed,
                    },
                    anchor,
                    attributes.clone(),
                    Bounds::new(start, end.max(start)),
                )
            }
            OpenHead::ListItem {
                rel_start,
                status,
                anchor,
                ..
            } => {
                let start = base + rel_start;
                let end = match self.close_of(open, depth).and_then(|close| self.item(close)) {
                    Some((stop, TileItem::Close(CloseTail::ListItem { rel_item_end, .. }))) => {
                        stop + rel_item_end
                    }
                    _ => self.end,
                };
                (
                    ContainerProps::ListItem { status: *status },
                    anchor.clone(),
                    Attributes::default(),
                    Bounds::new(start, end.max(start)),
                )
            }
            OpenHead::Directive {
                rel_start,
                name,
                anchor,
                attributes,
                ..
            } => {
                let start = base + rel_start;
                (
                    ContainerProps::Directive { name: name.clone() },
                    anchor.clone(),
                    attributes.clone(),
                    Bounds::new(start, self.end_of(open, depth).max(start)),
                )
            }
            OpenHead::Footnote { rel_start, label } => {
                let start = base + rel_start;
                (
                    ContainerProps::Footnote {
                        label: label.clone(),
                    },
                    None,
                    Attributes::default(),
                    Bounds::new(start, self.end_of(open, depth).max(start)),
                )
            }
            OpenHead::Definition { .. } | OpenHead::PeerDefBody { .. } => return None,
        })
    }

    /// The nodes and containers of `tile`.
    pub(crate) fn plan(&self, tile: usize) -> Option<Plan> {
        let (base, rec) = self.tree.tile_at(tile)?;
        let mut work = Work {
            reader: self,
            tile,
            base,
            rec,
            plan: Plan {
                bounds: Bounds::new(base, base + rec.tile_bytes),
                heads: vec![],
                nodes: vec![],
                roots: vec![],
                piece: None,
            },
            scopes: vec![Scope::default()],
            lists: vec![],
            cursor: base,
            closed: vec![],
        };
        if tile == 0 {
            if let Some(node) = &rec.rel_metadata {
                work.root(node, None);
            }
        }
        for depth in 0..entry_depth(rec) {
            let Some(open) = self.open_of(tile, depth) else {
                break;
            };
            work.enter(open, depth);
        }
        work.carried();
        for (index, item) in rec.rel_items.iter().enumerate() {
            match item {
                TileItem::Open(_) => {
                    let depth = work.scopes.len() - 1;
                    work.enter(Spot { tile, item: index }, depth);
                }
                TileItem::Close(tail) => work.leave(tail),
                TileItem::Node(node) => work.node(index, node),
                TileItem::ItemStep { .. } => {}
            }
        }
        Some(work.done())
    }
}

/// The walk over the items of one tile.
struct Work<'a, 'b> {
    reader: &'b Reader<'a>,
    tile: usize,
    base: usize,
    rec: &'a BlockRecord,
    plan: Plan,
    scopes: Vec<Scope>,
    /// The lists looked up from their first item in the tile.
    lists: Vec<(usize, u8)>,
    /// Where the last item ended.
    cursor: usize,
    /// The closed containers that no content came after.
    closed: Vec<u16>,
}

impl Work<'_, '_> {
    fn stop(&self) -> usize {
        self.base + self.rec.tile_bytes
    }

    fn head(
        &mut self,
        fields: (ContainerProps, Option<String>, Attributes, Bounds),
        outer: Option<u16>,
        extent: Bounds,
        heads: Option<u32>,
    ) -> u16 {
        let (props, anchor, attributes, bounds) = fields;
        self.plan.heads.push(Head {
            head: ContainerHead {
                props,
                anchor,
                attributes,
                opener: heads.map(|head_nodes| ContainerOpener {
                    bounds: Bounds::new(bounds.start, bounds.start),
                    head_nodes,
                }),
                outer,
            },
            bounds,
            extent,
            frame: false,
            reach: extent,
            sealed: false,
        });
        narrow(self.plan.heads.len() - 1)
    }

    fn root(&mut self, node: &Node, head: Option<u16>) -> usize {
        let (node, _) = clone_shifted(node, self.base);
        self.cursor = self.cursor.max(node.span.end);
        self.plan.nodes.push(node);
        self.plan.roots.push(head);
        self.plan.nodes.len() - 1
    }

    /// Widen the share of the tile that `head` holds.
    fn stretch(&mut self, head: u16, from: usize, to: usize) {
        let extent = &mut self.plan.heads[usize::from(head)].extent;
        let start = extent.start.min(from);
        let end = extent.end.max(to).max(start);
        *extent = Bounds::new(start, end);
    }

    /// Content starts at `from`: the containers closed before it reach
    /// up to there.
    fn settle(&mut self, from: usize) {
        for head in core::mem::take(&mut self.closed) {
            let head = &mut self.plan.heads[usize::from(head)];
            head.reach = Bounds::new(head.extent.start, head.extent.end.max(from));
        }
    }

    fn scope(&mut self) -> &mut Scope {
        self.scopes.last_mut().expect("expected a scope")
    }

    /// The head of the list of `marker` that the item at `at` in the
    /// current scope is in.
    fn list(&mut self, at: usize, marker: u8, from: usize) -> Option<u16> {
        if let Some(Group::List(other, head)) = self.scope().group {
            if other == marker {
                return Some(head);
            }
        }
        let depth = self.scopes.len() - 1;
        let tree = self.reader.tree;
        let span = if self.lists.contains(&(depth, marker)) {
            tree.list_span_from_item(self.tile, at, depth, marker)
        } else {
            self.lists.push((depth, marker));
            tree.list_span_for_marker(self.tile, self.rec, depth, marker)
        }?;
        let (props, anchor) = self.reader.list_head(&span, depth, marker)?;
        let local = span.start_tile == self.tile && span.span.start >= self.base;
        let outer = self.scope().frame;
        let head = self.head(
            (props, anchor, Attributes::default(), span.span),
            outer,
            Bounds::new(from, from),
            local.then_some(0),
        );
        let scope = self.scope();
        scope.group = Some(Group::List(marker, head));
        scope.last = Some(head);
        Some(head)
    }

    /// The head of the definition list that the peer at `spot` is in, and
    /// its definition.
    fn definitions(&mut self, spot: Spot, from: usize) -> Option<(u16, DefInfo)> {
        let depth = self.scopes.len() - 1;
        let info = self.reader.definition_of(spot, depth)?;
        if let Some(Group::Definitions(head)) = self.scope().group {
            return Some((head, info));
        }
        let local = spot.tile == self.tile && info.first && info.index == 0;
        let outer = self.scope().frame;
        let head = self.head(
            (
                ContainerProps::DefinitionList,
                None,
                Attributes::default(),
                info.list,
            ),
            outer,
            Bounds::new(from, from),
            local.then_some(0),
        );
        let scope = self.scope();
        scope.group = Some(Group::Definitions(head));
        scope.last = Some(head);
        Some((head, info))
    }

    /// The head of body `index` of the definition `info`.
    fn body(
        &mut self,
        info: &DefInfo,
        index: u32,
        list: u16,
        extent: Bounds,
        heads: Option<u32>,
    ) -> u16 {
        let head = self.head(
            (
                ContainerProps::Definition {
                    compact: info.compact,
                    body_index: index,
                },
                None,
                Attributes::default(),
                info.bounds,
            ),
            Some(list),
            extent,
            heads,
        );
        self.plan.heads[usize::from(head)].frame = true;
        self.stretch(list, extent.start, extent.end);
        if extent.end < self.stop() {
            self.closed.push(head);
        }
        head
    }

    /// Open the container that the item at `open` opens in the scope at
    /// `depth`: here, or in a tile before this one.
    fn enter(&mut self, open: Spot, depth: usize) {
        let reader = self.reader;
        let local = open.tile == self.tile;
        let Some((base, TileItem::Open(item))) = reader.item(open) else {
            self.scopes.push(Scope::default());
            return;
        };
        let stop = self.stop();
        let from = match item {
            OpenHead::Callout { rel_start, .. }
            | OpenHead::ListItem { rel_start, .. }
            | OpenHead::Directive { rel_start, .. }
            | OpenHead::Footnote { rel_start, .. }
            | OpenHead::Definition { rel_start, .. }
                if local =>
            {
                base + rel_start
            }
            _ if local => self.cursor,
            _ => self.base,
        };
        if local && !matches!(item, OpenHead::PeerDefBody { .. }) {
            self.settle(from);
        }
        let frame = match item {
            OpenHead::Callout { rel_title, .. } => {
                self.scope().group = None;
                let outer = self.scope().frame;
                let Some(fields) = reader.frame(open, depth) else {
                    return self.scopes.push(Scope::default());
                };
                let titles = rel_title.as_ref().map_or(0, Vec::len);
                let head = self.head(
                    fields,
                    outer,
                    Bounds::new(from, stop),
                    local.then_some(narrow_wide(titles)),
                );
                if local {
                    for node in rel_title.iter().flatten() {
                        self.root(node, Some(head));
                    }
                }
                head
            }
            OpenHead::Directive { rel_label, .. } => {
                self.scope().group = None;
                let outer = self.scope().frame;
                let Some(fields) = reader.frame(open, depth) else {
                    return self.scopes.push(Scope::default());
                };
                let labels = usize::from(rel_label.is_some());
                let head = self.head(
                    fields,
                    outer,
                    Bounds::new(from, stop),
                    local.then_some(narrow_wide(labels)),
                );
                self.plan.heads[usize::from(head)].sealed = reader.sealed(open, depth);
                if local {
                    if let Some(node) = rel_label {
                        self.root(node, Some(head));
                    }
                }
                head
            }
            OpenHead::Footnote { .. } => {
                self.scope().group = None;
                let outer = self.scope().frame;
                let Some(fields) = reader.frame(open, depth) else {
                    return self.scopes.push(Scope::default());
                };
                self.head(fields, outer, Bounds::new(from, stop), local.then_some(0))
            }
            OpenHead::ListItem { marker, .. } => {
                let list = self.list(open.item, *marker, from);
                let (Some(list), Some(fields)) = (list, reader.frame(open, depth)) else {
                    return self.scopes.push(Scope::default());
                };
                self.stretch(list, from, from);
                self.head(
                    fields,
                    Some(list),
                    Bounds::new(from, stop),
                    local.then_some(0),
                )
            }
            OpenHead::Definition {
                rel_term,
                prior_items,
                ..
            } => {
                if !matches!(self.scope().group, Some(Group::Definitions(_))) {
                    self.scope().group = None;
                }
                let Some((list, info)) = self.definitions(open, from) else {
                    return self.scopes.push(Scope::default());
                };
                let mut heads = local.then_some(narrow_wide(rel_term.len()));
                if local {
                    let mut at = from;
                    for (index, nodes) in prior_items.iter().enumerate() {
                        let end = nodes.last().map_or(at, |node| self.base + node.span.end);
                        let head = self.body(
                            &info,
                            narrow_wide(index),
                            list,
                            Bounds::new(at, end.max(at)),
                            heads.take(),
                        );
                        if index == 0 {
                            for node in rel_term {
                                self.root(node, Some(head));
                            }
                        }
                        for node in nodes {
                            self.root(node, Some(head));
                        }
                        at = end.max(at);
                    }
                    let head = self.body(
                        &info,
                        narrow_wide(prior_items.len()),
                        list,
                        Bounds::new(at, stop),
                        heads.take(),
                    );
                    if prior_items.is_empty() {
                        for node in rel_term {
                            self.root(node, Some(head));
                        }
                    }
                    head
                } else {
                    self.body(
                        &info,
                        narrow_wide(prior_items.len()),
                        list,
                        Bounds::new(from, stop),
                        heads.take(),
                    )
                }
            }
            OpenHead::PeerDefBody { .. } => {
                if !matches!(self.scope().group, Some(Group::Definitions(_))) {
                    self.scope().group = None;
                }
                let Some((list, info)) = self.definitions(open, from) else {
                    return self.scopes.push(Scope::default());
                };
                self.body(&info, info.index, list, Bounds::new(from, stop), None)
            }
        };
        self.plan.heads[usize::from(frame)].frame = true;
        self.scopes.push(Scope {
            frame: Some(frame),
            group: None,
            last: None,
        });
    }

    /// The table or fenced block that is open where the tile starts.
    fn carried(&mut self) {
        let depth = self.scopes.len() - 1;
        let outer = self.scope().frame;
        let start = Bounds::new(self.base, self.base);
        if self.rec.enters_table() {
            if let Some((columns, bounds)) = self.reader.table_at(self.tile, depth) {
                let anchor = self.reader.anchor_at(bounds.end, depth);
                let head = self.head(
                    (
                        ContainerProps::Table { columns },
                        anchor,
                        Attributes::default(),
                        bounds,
                    ),
                    outer,
                    start,
                    None,
                );
                let scope = self.scope();
                scope.group = Some(Group::Table(head));
                scope.last = Some(head);
            }
        } else if self.rec.enters_code() {
            if let Some((props, anchor, attributes, bounds, sealed)) =
                self.reader.code_at(self.tile)
            {
                let head = self.head((props, anchor, attributes, bounds), outer, start, None);
                self.plan.heads[usize::from(head)].sealed = sealed;
                let scope = self.scope();
                scope.group = Some(Group::Code(head));
                scope.last = Some(head);
            }
        }
    }

    /// Close the innermost container.
    fn leave(&mut self, tail: &CloseTail) {
        if self.scopes.len() < 2 {
            return;
        }
        let scope = self.scopes.pop().expect("expected a scope");
        let end = self.base
            + match tail {
                CloseTail::Callout { rel_end }
                | CloseTail::Directive { rel_end }
                | CloseTail::Footnote { rel_end }
                | CloseTail::DefBody { rel_end } => *rel_end,
                CloseTail::ListItem { rel_item_end, .. } => *rel_item_end,
            };
        let end = end.max(self.cursor);
        self.cursor = end;
        let Some(frame) = scope.frame else {
            return;
        };
        let head = &mut self.plan.heads[usize::from(frame)];
        let start = head.extent.start;
        head.extent = Bounds::new(start, end.max(start));
        head.reach = head.extent;
        self.closed.push(frame);
        let outer = head.head.outer;
        let member = outer.filter(|outer| !self.plan.heads[usize::from(*outer)].frame);
        if let Some(group) = member {
            self.stretch(group, start, end);
        }
        self.scope().last = member.or(Some(frame));
    }

    /// One complete item of the current scope.
    #[allow(clippy::too_many_lines)]
    fn node(&mut self, index: usize, node: &TileNode) {
        let reader = self.reader;
        let depth = self.scopes.len() - 1;
        let spot = Spot {
            tile: self.tile,
            item: index,
        };
        let frame = self.scope().frame;
        let from = match node {
            TileNode::Block(node)
            | TileNode::Definition(node)
            | TileNode::ListItem { node, .. }
            | TileNode::TableRow { node } => Some(node.span.start),
            TileNode::TableStart { rel_span, .. } | TileNode::CodeFencedStart { rel_span, .. } => {
                Some(rel_span.start)
            }
            TileNode::AnchorLine { rel_line_span, .. } => Some(rel_line_span.start),
            TileNode::PeerDefBody { .. } | TileNode::CodeFencedPiece { .. } => None,
        };
        if let Some(from) = from {
            self.settle(self.base + from);
        }
        match node {
            TileNode::Block(node) => {
                self.scope().group = None;
                self.scope().last = None;
                let at = self.root(node, frame);
                let fits = node.anchor.is_none()
                    && matches!(
                        node.kind,
                        Kind::List { .. } | Kind::Callout { .. } | Kind::Table { .. }
                    );
                if fits {
                    if let Some((id, end)) = reader.tail_anchor(spot, depth) {
                        let node = &mut self.plan.nodes[at];
                        node.anchor = Some(id);
                        node.span = Bounds::new(node.span.start, end.max(node.span.start));
                    }
                }
            }
            TileNode::ListItem { marker, node, .. } => {
                let from = self.base + node.span.start;
                if !matches!(self.scope().group, Some(Group::List(..))) {
                    self.scope().group = None;
                }
                let list = self.list(index, *marker, from);
                self.root(node, list.or(frame));
                if let Some(list) = list {
                    self.stretch(list, from, self.base + node.span.end);
                    self.scope().last = Some(list);
                }
            }
            TileNode::Definition(node) => {
                if !matches!(self.scope().group, Some(Group::Definitions(_))) {
                    self.scope().group = None;
                }
                let from = self.base + node.span.start;
                let Kind::Definition { term, bodies, .. } = &node.kind else {
                    return;
                };
                let Some((list, info)) = self.definitions(spot, from) else {
                    return;
                };
                let mut heads = Some(narrow_wide(term.len()));
                let mut at = from;
                for (index, nodes) in bodies.iter().enumerate() {
                    let last = index + 1 == bodies.len();
                    let end = if last {
                        self.base + node.span.end
                    } else {
                        nodes.last().map_or(at, |node| self.base + node.span.end)
                    };
                    let head = self.body(
                        &info,
                        narrow_wide(index),
                        list,
                        Bounds::new(at, end.max(at)),
                        heads.take(),
                    );
                    if index == 0 {
                        for node in term {
                            self.root(node, Some(head));
                        }
                    }
                    for node in nodes {
                        self.root(node, Some(head));
                    }
                    at = end.max(at);
                }
                self.cursor = self.cursor.max(self.base + node.span.end);
                self.scope().last = Some(list);
            }
            TileNode::PeerDefBody { rel_end, content } => {
                if !matches!(self.scope().group, Some(Group::Definitions(_))) {
                    self.scope().group = None;
                }
                let from = self.cursor;
                let Some((list, info)) = self.definitions(spot, from) else {
                    return;
                };
                let end = self.base + content.last().map_or(*rel_end, Node::end).max(*rel_end);
                let head = self.body(&info, info.index, list, Bounds::new(from, end.max(from)), None);
                for node in content {
                    self.root(node, Some(head));
                }
                self.cursor = self.cursor.max(end);
                self.scope().last = Some(list);
            }
            TileNode::TableStart {
                rel_span,
                columns,
                head,
                rows,
            } => {
                let start = self.base + rel_span.start;
                let end =
                    self.base + rows.last().map_or(rel_span.end, Node::end).max(rel_span.end);
                let table = self.head(
                    (
                        ContainerProps::Table {
                            columns: columns.clone(),
                        },
                        None,
                        Attributes::default(),
                        Bounds::new(start, end),
                    ),
                    frame,
                    Bounds::new(start, end),
                    Some(narrow_wide(head.len())),
                );
                for node in head.iter().chain(rows) {
                    self.root(node, Some(table));
                }
                self.cursor = self.cursor.max(end);
                let scope = self.scope();
                scope.group = Some(Group::Table(table));
                scope.last = Some(table);
            }
            TileNode::TableRow { node } => {
                let (start, end) = (self.base + node.span.start, self.base + node.span.end);
                let table = if let Some(Group::Table(table)) = self.scope().group {
                    table
                } else {
                    let cells = match &node.kind {
                        Kind::TableRow { cells } => cells.len(),
                        _ => 0,
                    };
                    let table = self.head(
                        (
                            ContainerProps::Table {
                                columns: vec![Flow::None; cells],
                            },
                            None,
                            Attributes::default(),
                            Bounds::new(start, end),
                        ),
                        frame,
                        Bounds::new(start, end),
                        Some(0),
                    );
                    self.scope().group = Some(Group::Table(table));
                    table
                };
                self.root(node, Some(table));
                self.stretch(table, start, end);
                let head = &mut self.plan.heads[usize::from(table)];
                if head.head.opener.is_some() {
                    head.bounds = Bounds::new(head.bounds.start, head.bounds.end.max(end));
                }
                self.scope().last = Some(table);
            }
            TileNode::CodeFencedStart {
                rel_span,
                info,
                language,
                is_formula,
                finishes,
                fence_closed,
                anchor,
                attributes,
                literal,
            } => {
                let bounds = Bounds::new(self.base + rel_span.start, self.base + rel_span.end);
                let fields = if *is_formula {
                    (
                        ContainerProps::FormulaBlock,
                        None,
                        Attributes::default(),
                        bounds,
                    )
                } else {
                    (
                        ContainerProps::CodeBlock {
                            info: info.clone(),
                            language: language.clone(),
                            fenced: true,
                            closed: *fence_closed,
                        },
                        anchor.clone(),
                        attributes.clone(),
                        bounds,
                    )
                };
                let code = self.head(fields, frame, bounds, Some(0));
                self.plan.heads[usize::from(code)].sealed = *fence_closed;
                self.plan.piece = Some(LeafPiece {
                    bounds,
                    literal: literal.clone(),
                });
                self.cursor = self.cursor.max(bounds.end);
                let scope = self.scope();
                scope.group = (!finishes).then_some(Group::Code(code));
                scope.last = Some(code);
            }
            TileNode::CodeFencedPiece {
                rel_end,
                finishes,
                literal,
                ..
            } => {
                let Some(Group::Code(code)) = self.scope().group else {
                    return;
                };
                let start = self.plan.heads[usize::from(code)].extent.start;
                let end = rel_end.map_or(self.cursor, |end| self.base + end).max(start);
                self.stretch(code, start, end);
                self.plan.piece = Some(LeafPiece {
                    bounds: Bounds::new(start, end),
                    literal: literal.clone(),
                });
                self.cursor = self.cursor.max(end);
                if *finishes {
                    self.scope().group = None;
                }
            }
            TileNode::AnchorLine {
                rel_id_span,
                rel_line_span,
                id,
                ..
            } => self.anchor(spot, *rel_id_span, *rel_line_span, id),
        }
    }

    /// A block identifier line: the anchor of the list, callout or table
    /// before it, or else a paragraph.
    fn anchor(&mut self, spot: Spot, name: Bounds, line: Bounds, id: &str) {
        let reader = self.reader;
        let depth = self.scopes.len() - 1;
        let frame = self.scope().frame;
        let (start, end) = (self.base + name.start, self.base + name.end);
        self.scope().group = None;
        let Some(peer) = reader.attaches(spot, depth) else {
            let text = Node::new(
                Kind::Text {
                    literal: format!("#{id}#"),
                },
                name,
            );
            let node = Node::new(
                Kind::Paragraph {
                    content: vec![text],
                },
                line,
            );
            self.root(&node, frame);
            self.scope().last = None;
            return;
        };
        self.cursor = self.cursor.max(end);
        let last = self.scope().last;
        let head = if let Some(head) = last {
            Some(head)
        } else if peer.tile == self.tile {
            // A complete node of this tile, which has the anchor.
            None
        } else {
            let fields = reader.item(peer).and_then(|(base, item)| match item {
                TileItem::Node(TileNode::Block(node)) => {
                    let props = match &node.kind {
                        Kind::Callout {
                            variant, collapsed, ..
                        } => ContainerProps::Callout {
                            variant: variant.clone(),
                            collapsed: *collapsed,
                        },
                        Kind::List {
                            flavor,
                            start,
                            delimiter,
                            tight,
                            ..
                        } => ContainerProps::List {
                            flavor: *flavor,
                            start: *start,
                            delimiter: *delimiter,
                            tight: *tight,
                        },
                        Kind::Table { columns, .. } => ContainerProps::Table {
                            columns: columns.clone(),
                        },
                        _ => return None,
                    };
                    let from = base + node.span.start;
                    Some((
                        props,
                        Some(id.to_string()),
                        node.attributes.clone(),
                        Bounds::new(from, end.max(from)),
                    ))
                }
                TileItem::Node(TileNode::ListItem { marker, .. })
                | TileItem::Open(OpenHead::ListItem { marker, .. }) => {
                    let span = reader.tree.list_span_of_tail(peer.tile, depth, *marker)?;
                    let (props, anchor) = reader.list_head(&span, depth, *marker)?;
                    Some((props, anchor, Attributes::default(), span.span))
                }
                TileItem::Node(TileNode::TableStart { .. } | TileNode::TableRow { .. }) => {
                    let (columns, bounds) = reader.table_at(peer.tile, depth)?;
                    Some((
                        ContainerProps::Table { columns },
                        Some(id.to_string()),
                        Attributes::default(),
                        Bounds::new(bounds.start, bounds.end.max(end)),
                    ))
                }
                TileItem::Open(OpenHead::Callout { .. }) => reader.frame(peer, depth),
                _ => None,
            });
            fields.map(|fields| self.head(fields, frame, Bounds::new(start, end), None))
        };
        if let Some(head) = head {
            self.stretch(head, start, end);
            let head = &mut self.plan.heads[usize::from(head)];
            if head.head.anchor.is_none() {
                head.head.anchor = Some(id.to_string());
                head.bounds = Bounds::new(head.bounds.start, head.bounds.end.max(end));
            }
        }
        self.scope().last = None;
    }

    /// The plan, with what the end of the tile settles.
    fn done(mut self) -> Plan {
        let reader = self.reader;
        let stop = self.stop();
        self.settle(stop);
        // A table that starts here and goes on, and the anchor of one that
        // ends here.
        let depth = self.scopes.len() - 1;
        if let Some(Group::Table(table)) = self.scope().group {
            let at = usize::from(table);
            if self.plan.heads[at].head.opener.is_some() {
                if self.rec.leaves_table() {
                    if let Some((_, bounds)) = reader.table_at(self.tile, depth) {
                        self.plan.heads[at].bounds = bounds;
                        self.plan.heads[at].head.anchor = reader.anchor_at(bounds.end, depth);
                    }
                } else if self.plan.heads[at].head.anchor.is_none() {
                    let last = self.rec.rel_items.len().saturating_sub(1);
                    let spot = Spot {
                        tile: self.tile,
                        item: last,
                    };
                    if let Some((id, end)) = reader.tail_anchor(spot, depth) {
                        let head = &mut self.plan.heads[at];
                        head.head.anchor = Some(id);
                        head.bounds = Bounds::new(head.bounds.start, end.max(head.bounds.start));
                    }
                }
            }
        }
        // A fenced block that starts here and goes on.
        if let Some(Group::Code(code)) = self.scope().group {
            let at = usize::from(code);
            if self.plan.heads[at].head.opener.is_some() && self.rec.leaves_code() {
                if let Some((props, anchor, attributes, bounds, sealed)) =
                    reader.code_at(self.tile)
                {
                    let head = &mut self.plan.heads[at];
                    head.head.props = props;
                    head.head.anchor = anchor;
                    head.head.attributes = attributes;
                    head.bounds = bounds;
                    head.sealed = sealed;
                }
            }
        }
        // What is open where the tile ends holds the rest of it.
        for index in 1..self.scopes.len() {
            let Some(frame) = self.scopes[index].frame else {
                continue;
            };
            let head = &self.plan.heads[usize::from(frame)];
            let start = head.extent.start;
            if let Some(outer) = head.head.outer {
                if !self.plan.heads[usize::from(outer)].frame {
                    self.stretch(outer, start, stop);
                }
            }
        }
        // Each opener runs to the first content of its container.
        for at in 0..self.plan.heads.len() {
            let Some(opener) = self.plan.heads[at].head.opener else {
                continue;
            };
            let head = &self.plan.heads[at];
            let mut end = head.extent.end;
            let mut seen = 0;
            for (node, root) in self.plan.nodes.iter().zip(&self.plan.roots) {
                if *root == Some(narrow(at)) {
                    if seen >= opener.head_nodes {
                        end = end.min(node.span.start);
                    }
                    seen += 1;
                }
            }
            for other in &self.plan.heads {
                if other.head.outer == Some(narrow(at)) {
                    end = end.min(other.extent.start);
                }
            }
            let start = head.bounds.start;
            self.plan.heads[at].head.opener = Some(ContainerOpener {
                bounds: Bounds::new(start, end.max(start)),
                head_nodes: opener.head_nodes,
            });
        }
        self.plan
    }
}

/// A leaf event of a tile, and where it is in its events.
struct Leaf {
    bounds: Bounds,
    name: Name,
    /// The construct it is in; `0` for none.
    unit: u32,
    /// Whether it is in a fence of a block.
    fence: bool,
    /// How much containers with a prefix of their own it is in.
    frames: u16,
    /// The inline region it is in; `0` for none.
    host: u32,
}

/// A node of the forest of a tile: its span, the ordinal after its last
/// descendant, and the least span that holds it and its descendants (a
/// footnote in a citation starts before the citation).
type Flat = (Bounds, usize, Bounds);

enum Visit<'a> {
    Enter(&'a Node),
    Leave(usize),
}

/// The leaves of `events`, which are relative to `base`.
fn leaves(base: usize, events: &[Event], host: u32, units: &mut u32, list: &mut Vec<Leaf>) {
    let mut stack: Vec<(u32, bool, u16)> = vec![];
    let (mut unit, mut fence, mut frames) = (0, false, 0);
    let mut index = 0;
    while index < events.len() {
        let event = &events[index];
        if event.kind == Step::Exit {
            if let Some(last) = stack.pop() {
                (unit, fence, frames) = last;
            }
            index += 1;
            continue;
        }
        if let Some(exit) = events.get(index + 1).filter(|next| next.kind == Step::Exit) {
            // A linked leaf of the block events is a share of an inline
            // region, whose own events hold its bytes.
            let linked = host == 0 && event.link.is_some();
            if !linked && exit.point.index > event.point.index {
                list.push(Leaf {
                    bounds: Bounds::new(base + event.point.index, base + exit.point.index),
                    name: event.name,
                    unit,
                    fence,
                    frames,
                    host,
                });
            }
            index += 2;
            continue;
        }
        stack.push((unit, fence, frames));
        match event.name.sort() {
            Sort::Whole => {
                *units += 1;
                unit = *units;
                fence = false;
            }
            Sort::Part => {
                fence |= matches!(
                    event.name,
                    Name::CodeFencedFence
                        | Name::FormulaFence
                        | Name::DirectiveContainerFence
                        | Name::CommentFence
                );
            }
            _ => {}
        }
        if matches!(
            event.name,
            Name::BlockQuote
                | Name::ListItem
                | Name::FootnoteDefinition
                | Name::DirectiveContainer
                | Name::DefinitionBody
        ) {
            frames += 1;
        }
        index += 1;
    }
}

fn holds(outer: Bounds, inner: Bounds) -> bool {
    outer.start <= inner.start && inner.end <= outer.end
}

fn mark(role: MarkRole, state: MarkState, partner: Option<Partner>) -> Class {
    Class::Delimiter(Mark {
        role,
        state,
        partner,
    })
}

impl Reader<'_> {
    /// The plan and the tokens of `tile`.
    #[allow(clippy::too_many_lines)]
    pub(crate) fn read(&self, tile: usize) -> Option<(Plan, Vec<Token>)> {
        let plan = self.plan(tile)?;
        let (base, rec) = self.tree.tile_at(tile)?;
        let mut list = vec![];
        let mut units = 0;
        leaves(base, &rec.block_events, 0, &mut units, &mut list);
        for (index, host) in rec.hosts.iter().enumerate() {
            let host_id = narrow_wide(index + 1);
            leaves(base, &host.data.sub_events, host_id, &mut units, &mut list);
        }
        list.sort_by_key(|leaf| leaf.bounds.start);

        // The forest in pre-order.
        let mut flat: Vec<Flat> = vec![];
        let mut left: Vec<Visit> = plan.nodes.iter().rev().map(Visit::Enter).collect();
        while let Some(visit) = left.pop() {
            match visit {
                Visit::Enter(node) => {
                    left.push(Visit::Leave(flat.len()));
                    flat.push((node.span, 0, node.span));
                    left.extend(node.owned().into_iter().rev().map(Visit::Enter));
                }
                Visit::Leave(at) => {
                    let mut hull = flat[at].2;
                    let mut inner = at + 1;
                    while inner < flat.len() {
                        let other = flat[inner].2;
                        hull = Bounds::new(hull.start.min(other.start), hull.end.max(other.end));
                        inner = flat[inner].1;
                    }
                    flat[at].1 = flat.len();
                    flat[at].2 = hull;
                }
            }
        }

        let mut tokens: Vec<Token> = Vec::with_capacity(list.len());
        let mut open: Vec<usize> = vec![];
        let mut next = 0;
        // Delimiters of constructs, and of the fences of containers.
        let mut members: Vec<(u32, usize)> = vec![];
        let mut fences: Vec<(u16, usize)> = vec![];
        for (index, leaf) in list.iter().enumerate() {
            let bounds = leaf.bounds;
            while open
                .last()
                .is_some_and(|at| flat[*at].2.end <= bounds.start)
            {
                open.pop();
            }
            while next < flat.len() && flat[next].2.start <= bounds.start {
                // A node that starts in one that is not around it (the
                // cell that fills up a short row) waits for that one.
                if open.last().is_some_and(|at| next >= flat[*at].1) {
                    break;
                }
                if flat[next].2.end <= bounds.start {
                    next = flat[next].1;
                } else {
                    open.push(next);
                    next += 1;
                }
            }
            let sort = leaf.name.sort();
            let node = open
                .iter()
                .rev()
                .find(|at| holds(flat[**at].0, bounds))
                .map(|at| TokenOwner::Node(narrow_wide(*at)));
            let inner = |fits: &dyn Fn(&Head) -> bool| {
                plan.heads
                    .iter()
                    .enumerate()
                    .rev()
                    .find(|(_, head)| holds(head.extent, bounds) && fits(head))
                    .map(|(at, _)| narrow(at))
            };
            // A prefix is of the container its events are in: a head, or a
            // complete node. Past the end of a complete node, on a blank
            // line, it is of the innermost head.
            let prefix = if sort == Sort::Prefix && leaf.frames > 0 {
                let mut chain = plan
                    .heads
                    .iter()
                    .enumerate()
                    .filter(|(_, head)| head.frame && holds(head.reach, bounds))
                    .map(|(at, _)| TokenOwner::Container(narrow(at)));
                let found = chain.by_ref().nth(usize::from(leaf.frames) - 1);
                found.or_else(|| {
                    node.is_none()
                        .then(|| {
                            plan.heads
                                .iter()
                                .enumerate()
                                .rev()
                                .find(|(_, head)| head.frame && holds(head.reach, bounds))
                                .map(|(at, _)| TokenOwner::Container(narrow(at)))
                        })
                        .flatten()
                })
            } else {
                None
            };
            let owner = prefix
                .or(node)
                .or_else(|| inner(&|_| true).map(TokenOwner::Container))
                .unwrap_or(TokenOwner::Tile);
            let class = match sort {
                Sort::Content | Sort::Whole | Sort::Part => Class::Content,
                Sort::Prefix => Class::Prefix,
                Sort::Space => Class::Space,
                Sort::Literal => Class::Literal,
                Sort::Lone => mark(MarkRole::Open, MarkState::Paired, None),
                Sort::Unclosed => mark(MarkRole::Open, MarkState::Unclosed, None),
                Sort::UnclosedInner => mark(MarkRole::Inner, MarkState::Unclosed, None),
                Sort::Unmatched => mark(MarkRole::Close, MarkState::Unmatched, None),
                Sort::UnresolvedOpen => mark(MarkRole::Open, MarkState::Unresolved, None),
                Sort::UnresolvedClose => mark(MarkRole::Close, MarkState::Unresolved, None),
                Sort::Delimiter => {
                    let head = match leaf.name {
                        Name::CodeFencedFenceSequence | Name::FormulaSequence if leaf.fence => {
                            inner(&|head| {
                                matches!(
                                    head.head.props,
                                    ContainerProps::CodeBlock { .. } | ContainerProps::FormulaBlock
                                )
                            })
                        }
                        Name::DirectiveContainerSequence if leaf.fence => inner(&|head| {
                            matches!(head.head.props, ContainerProps::Directive { .. })
                        }),
                        _ => None,
                    };
                    match head {
                        Some(head) if node.is_none() => fences.push((head, index)),
                        _ => members.push((leaf.unit, index)),
                    }
                    mark(MarkRole::Open, MarkState::Paired, None)
                }
            };
            tokens.push(Token {
                bounds,
                class,
                owner,
            });
        }

        // The first and the last delimiter of a construct pair up.
        members.sort_by_key(|(unit, _)| *unit);
        let mut from = 0;
        while from < members.len() {
            let unit = members[from].0;
            let mut to = from;
            while to + 1 < members.len() && members[to + 1].0 == unit {
                to += 1;
            }
            let (first, last) = (members[from].1, members[to].1);
            if from == to || unit == 0 {
                // A lone fence opened a block that nothing closes.
                for (_, at) in &members[from..=to] {
                    if list[*at].fence {
                        tokens[*at].class = mark(MarkRole::Open, MarkState::Unclosed, None);
                    }
                }
            } else {
                for (_, at) in &members[from + 1..to] {
                    tokens[*at].class = mark(MarkRole::Inner, MarkState::Paired, None);
                }
                tokens[first].class = mark(
                    MarkRole::Open,
                    MarkState::Paired,
                    Some(Partner::Local(narrow_wide(last))),
                );
                tokens[last].class = mark(
                    MarkRole::Close,
                    MarkState::Paired,
                    Some(Partner::Local(narrow_wide(first))),
                );
            }
            from = to + 1;
        }

        // The fences of a container: both here, or one here and the other
        // in the tile at the other end of the container.
        fences.sort_by_key(|(head, _)| *head);
        let mut from = 0;
        while from < fences.len() {
            let head = fences[from].0;
            let mut to = from;
            while to + 1 < fences.len() && fences[to + 1].0 == head {
                to += 1;
            }
            let (first, last) = (fences[from].1, fences[to].1);
            let found = &plan.heads[usize::from(head)];
            tokens[first].owner = TokenOwner::Container(head);
            tokens[last].owner = TokenOwner::Container(head);
            if from == to {
                let role = if found.head.opener.is_some() {
                    MarkRole::Open
                } else {
                    MarkRole::Close
                };
                tokens[first].class = if found.sealed {
                    mark(role, MarkState::Paired, Some(Partner::Container(head)))
                } else {
                    mark(role, MarkState::Unclosed, None)
                };
            } else {
                tokens[first].class = mark(
                    MarkRole::Open,
                    MarkState::Paired,
                    Some(Partner::Local(narrow_wide(last))),
                );
                tokens[last].class = mark(
                    MarkRole::Close,
                    MarkState::Paired,
                    Some(Partner::Local(narrow_wide(first))),
                );
            }
            from = to + 1;
        }
        Some((plan, tokens))
    }

    /// The tile and the token of the delimiter that token `token` of
    /// `tile` pairs with.
    pub(crate) fn partner_of(&self, tile: usize, token: u32) -> Option<(usize, u32)> {
        let (plan, tokens) = self.read(tile)?;
        let Class::Delimiter(found) = tokens.get(token as usize)?.class else {
            return None;
        };
        match found.partner? {
            Partner::Local(other) => Some((tile, other)),
            Partner::Container(head) => {
                let head = plan.heads.get(usize::from(head))?;
                let at = match found.role {
                    MarkRole::Open => head.bounds.end.checked_sub(1)?,
                    MarkRole::Close => head.bounds.start,
                    MarkRole::Inner => return None,
                };
                let (other, _, _) = self.tree.tile_at_byte(at)?;
                let (far, list) = self.read(other)?;
                let sort = core::mem::discriminant(&head.head.props);
                list.iter()
                    .position(|token| match token.class {
                        Class::Delimiter(Mark {
                            role,
                            partner: Some(Partner::Container(at)),
                            ..
                        }) => {
                            let mate = &far.heads[usize::from(at)];
                            role != found.role
                                && mate.bounds == head.bounds
                                && core::mem::discriminant(&mate.head.props) == sort
                        }
                        _ => false,
                    })
                    .map(|at| (other, narrow_wide(at)))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::{DialectProfile, Session, Snapshot};

    fn sort_name(kind: &Kind) -> String {
        let text = format!("{kind:?}");
        let end = text.find([' ', '{', '(']).unwrap_or(text.len());
        text[..end].to_string()
    }

    fn head_name(props: &ContainerProps) -> &'static str {
        match props {
            ContainerProps::Callout { .. } => "Callout",
            ContainerProps::List { .. } => "List",
            ContainerProps::ListItem { .. } => "ListItem",
            ContainerProps::Table { .. } => "Table",
            ContainerProps::CodeBlock { .. } => "CodeBlock",
            ContainerProps::FormulaBlock => "FormulaBlock",
            ContainerProps::Footnote { .. } => "Footnote",
            ContainerProps::Directive { .. } => "DirectiveBlock",
            ContainerProps::DefinitionList => "DefinitionList",
            ContainerProps::Definition { .. } => "Definition",
        }
    }

    /// Whether `head` has the fields of `node`.
    fn same(head: &ContainerHead, node: &Node) -> bool {
        if head.anchor != node.anchor || head.attributes != node.attributes {
            return false;
        }
        match (&head.props, &node.kind) {
            (
                ContainerProps::Callout { variant, collapsed },
                Kind::Callout {
                    variant: other,
                    collapsed: folded,
                    ..
                },
            ) => variant == other && collapsed == folded,
            (
                ContainerProps::List {
                    flavor,
                    start,
                    delimiter,
                    tight,
                },
                Kind::List {
                    flavor: one,
                    start: two,
                    delimiter: three,
                    tight: four,
                    ..
                },
            ) => flavor == one && start == two && delimiter == three && tight == four,
            (ContainerProps::ListItem { status }, Kind::ListItem { status: other, .. }) => {
                status == other
            }
            (ContainerProps::Table { columns }, Kind::Table { columns: other, .. }) => {
                columns == other
            }
            (
                ContainerProps::CodeBlock {
                    info,
                    language,
                    fenced,
                    closed,
                },
                Kind::CodeBlock {
                    info: one,
                    language: two,
                    fenced: three,
                    closed: four,
                    ..
                },
            ) => info == one && language == two && fenced == three && closed == four,
            (ContainerProps::FormulaBlock, Kind::FormulaBlock { .. })
            | (ContainerProps::DefinitionList, Kind::DefinitionList { .. }) => true,
            (ContainerProps::Footnote { label }, Kind::Footnote { label: other, .. }) => {
                label == other
            }
            (ContainerProps::Directive { name }, Kind::DirectiveBlock { name: other, .. }) => {
                name == other
            }
            (
                ContainerProps::Definition {
                    compact,
                    body_index,
                },
                Kind::Definition {
                    compact: other,
                    bodies,
                    ..
                },
            ) => compact == other && (*body_index as usize) < bodies.len(),
            _ => false,
        }
    }

    fn walk<'a>(root: &'a Node, list: &mut Vec<&'a Node>) {
        let mut left = vec![root];
        while let Some(node) = left.pop() {
            list.push(node);
            left.extend(node.owned().into_iter().rev());
        }
    }

    /// The nodes and containers of each tile, put side to side, are the
    /// canonical tree.
    pub(crate) fn check_nodes(source: &str, snapshot: &Snapshot) {
        let document = snapshot.materialize_ast();
        let mut all = vec![];
        walk(&document, &mut all);
        let mut seen = std::collections::BTreeSet::new();
        seen.insert(core::ptr::from_ref(&document) as usize);
        let mut pieces: Vec<(Bounds, String)> = vec![];
        let mut at = 0;
        for tile in 0..snapshot.tile_count() {
            let nodes = snapshot.tile_nodes(tile).expect("expected a tile");
            assert_eq!(nodes.bounds.start, at, "tile start in {source:?}");
            at = nodes.bounds.end;
            assert_eq!(nodes.nodes.len(), nodes.roots.len());
            let mut found = vec![];
            for (index, head) in nodes.path.iter().enumerate() {
                let bounds = snapshot
                    .container_bounds(tile, narrow(index))
                    .expect("expected a container");
                let name = head_name(&head.props);
                let node = all.iter().copied().find(|node| {
                    node.span == bounds && sort_name(&node.kind) == name && same(head, node)
                });
                assert!(
                    node.is_some(),
                    "no node for head {index} {head:?} at {bounds:?} of tile {tile} in {source:?}\n{document:#?}"
                );
                if let Some(outer) = head.outer {
                    assert!(usize::from(outer) < index, "outer after in {source:?}");
                    let outer: &Node = found[usize::from(outer)];
                    if !matches!(head.props, ContainerProps::Definition { .. })
                        || !matches!(outer.kind, Kind::Definition { .. })
                    {
                        assert!(
                            outer
                                .owned()
                                .iter()
                                .any(|inner| core::ptr::eq(*inner, node.unwrap())),
                            "head {index} of tile {tile} is not in its outer in {source:?}"
                        );
                    }
                }
                found.push(node.unwrap());
                seen.insert(core::ptr::from_ref(node.unwrap()) as usize);
                if let Some(opener) = head.opener {
                    assert_eq!(opener.bounds.start, bounds.start);
                    assert!(opener.bounds.end <= nodes.bounds.end);
                }
            }
            for (node, root) in nodes.nodes.iter().zip(&nodes.roots) {
                let outer = root.map_or(&document, |head| found[usize::from(head)]);
                let inner = outer.owned().into_iter().find(|inner| *inner == node);
                assert!(
                    inner.is_some(),
                    "root {node:?} of tile {tile} is not in {:?} in {source:?}\n{document:#?}",
                    root.map(|head| &nodes.path[usize::from(head)])
                );
                let mut list = vec![];
                walk(inner.unwrap(), &mut list);
                seen.extend(list.into_iter().map(|node| core::ptr::from_ref(node) as usize));
            }
            if let Some(piece) = &nodes.piece {
                let code = nodes
                    .path
                    .iter()
                    .enumerate()
                    .rev()
                    .find(|(_, head)| {
                        matches!(
                            head.props,
                            ContainerProps::CodeBlock { .. } | ContainerProps::FormulaBlock
                        )
                    })
                    .expect("expected a fenced block for a piece");
                let bounds = snapshot.container_bounds(tile, narrow(code.0)).unwrap();
                assert!(piece.bounds.start >= nodes.bounds.start);
                assert!(piece.bounds.end <= nodes.bounds.end);
                match pieces.last_mut() {
                    Some((last, literal)) if *last == bounds => literal.push_str(&piece.literal),
                    _ => pieces.push((bounds, piece.literal.clone())),
                }
            }
        }
        assert_eq!(at, source.len(), "tiles cover {source:?}");
        for node in &all {
            assert!(
                seen.contains(&(core::ptr::from_ref(*node) as usize)),
                "no tile holds {node:?} in {source:?}"
            );
        }
        let trim: &[char] = &[' ', '\t', '\n', '\r'];
        for (bounds, literal) in pieces {
            let node = all
                .iter()
                .find(|node| {
                    node.span == bounds
                        && matches!(
                            node.kind,
                            Kind::CodeBlock { fenced: true, .. } | Kind::FormulaBlock { .. }
                        )
                })
                .expect("expected a fenced block");
            match &node.kind {
                Kind::CodeBlock { literal: whole, .. } => {
                    assert_eq!(&literal, whole, "pieces in {source:?}");
                }
                Kind::FormulaBlock { literal: whole } => {
                    assert_eq!(literal.trim_matches(trim), whole, "pieces in {source:?}");
                }
                _ => {}
            }
        }
    }

    /// The tokens of each tile partition it, each is in what holds it,
    /// and partners name each other.
    pub(crate) fn check_tokens(source: &str, snapshot: &Snapshot) {
        let mut at = 0;
        for tile in 0..snapshot.tile_count() {
            let nodes = snapshot.tile_nodes(tile).expect("expected a tile");
            let tokens = snapshot.tile_tokens(tile).expect("expected a tile");
            let mut flat = vec![];
            for node in &nodes.nodes {
                walk(node, &mut flat);
            }
            for (index, token) in tokens.iter().enumerate() {
                assert_eq!(
                    token.bounds.start, at,
                    "token {index} of tile {tile} in {source:?}: {tokens:?}"
                );
                assert!(token.bounds.end > at, "vacant token in {source:?}");
                at = token.bounds.end;
                match token.owner {
                    TokenOwner::Node(ordinal) => {
                        let node = flat.get(ordinal as usize).expect("expected a node");
                        assert!(
                            holds(node.span, token.bounds),
                            "token {token:?} outside {node:?} in {source:?}"
                        );
                        for inner in node.owned() {
                            assert!(
                                !holds(inner.span, token.bounds),
                                "token {token:?} of {node:?} in its {inner:?} in {source:?}"
                            );
                        }
                    }
                    TokenOwner::Container(head) => {
                        assert!(usize::from(head) < nodes.path.len());
                        let inside = flat.iter().any(|node| holds(node.span, token.bounds));
                        let fence = matches!(
                            token.class,
                            Class::Delimiter(Mark {
                                partner: Some(Partner::Container(_)),
                                ..
                            }) | Class::Delimiter(Mark {
                                state: MarkState::Unclosed,
                                ..
                            })
                        );
                        assert!(
                            !inside || token.class == Class::Prefix || fence,
                            "token {token:?} of a container is in a node in {source:?}"
                        );
                    }
                    TokenOwner::Tile => {
                        assert!(
                            !flat.iter().any(|node| holds(node.span, token.bounds)),
                            "token {token:?} of the tile is in a node in {source:?}"
                        );
                    }
                }
                if let Class::Delimiter(Mark {
                    partner: Some(partner),
                    role,
                    ..
                }) = token.class
                {
                    let (far, other) = snapshot
                        .partner_of(tile, narrow_wide(index))
                        .unwrap_or_else(|| panic!("no partner of {token:?} in {source:?}"));
                    assert_eq!(
                        snapshot.partner_of(far, other),
                        Some((tile, narrow_wide(index))),
                        "partner of the partner of {token:?} in {source:?}"
                    );
                    if let Partner::Local(other) = partner {
                        let mate = &tokens[other as usize];
                        assert_eq!(mate.owner, token.owner, "owners of a pair in {source:?}");
                        assert_ne!(role, MarkRole::Inner);
                    } else {
                        assert_ne!(far, tile, "the fences of a split block in {source:?}");
                    }
                }
            }
            assert_eq!(at, nodes.bounds.end, "tokens cover tile {tile} in {source:?}");
        }
        assert_eq!(at, source.len());
    }

    #[test]
    fn tile_tokens_partition_the_source() {
        for source in &crate::samples::inputs() {
            let session = Session::open(source, DialectProfile::core()).expect("expected a session");
            check_tokens(source, &session.snapshot());
        }
    }

    #[test]
    fn tile_nodes_make_the_tree() {
        for source in &crate::samples::inputs() {
            let session = Session::open(source, DialectProfile::core()).expect("expected a session");
            check_nodes(source, &session.snapshot());
        }
    }
}

#[cfg(test)]
mod scratch {
    use crate::session::{DialectProfile, Session};

    #[test]
    fn dump_tiles() {
        let source = std::env::var("SRC").unwrap().replace("\\n", "\n");
        let session = Session::open(&source, DialectProfile::core()).unwrap();
        let snap = session.snapshot();
        println!("=== {source:?}");
        let mut at = 0;
        for (index, (_, rec)) in snap.state.tree.iter_tiles().into_iter().enumerate() {
            println!(
                " tile {index} {:?} in={} kept={} out={}",
                &source[at..at + rec.tile_bytes],
                rec.entry_state.containers.len(),
                rec.kept_depth,
                rec.exit_state.containers.len(),
            );
            for item in rec.rel_items.iter() {
                let text = format!("{item:?}");
                println!("    {}", &text[..text.len().min(300)]);
            }
            if std::env::var("EV").is_ok() {
                let mut depth = 0;
                for event in rec.block_events.iter() {
                    if event.kind == crate::event::Kind::Exit { depth -= 1; }
                    println!("    {}{:?} {:?} @{} {}", "  ".repeat(depth), event.kind, event.name, event.point.index, if event.link.is_some() {"LINK"} else {""});
                    if event.kind == crate::event::Kind::Enter { depth += 1; }
                }
            }
            println!("    => {:?}", snap.tile_nodes(index).map(|n| n.path));
            if std::env::var("TOK").is_ok() {
                for (i, token) in snap.tile_tokens(index).unwrap().iter().enumerate() {
                    println!("    {i} {:?} {:?} {:?}", &source[token.bounds.start..token.bounds.end], token.class, token.owner);
                }
                for host in &rec.hosts {
                    let mut depth = 0;
                    for event in &host.data.sub_events {
                        if event.kind == crate::event::Kind::Exit { depth -= 1; }
                        println!("       {}{:?} {:?} @{}", "  ".repeat(depth), event.kind, event.name, event.point.index);
                        if event.kind == crate::event::Kind::Enter { depth += 1; }
                    }
                }
            }
            at += rec.tile_bytes;
        }
        println!("{:#?}", snap.materialize_ast());
    }
}
