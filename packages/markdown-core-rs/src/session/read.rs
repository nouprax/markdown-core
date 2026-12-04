//! Read-only derivations from one [`Snapshot`][crate::session::Snapshot]: text, tokens and per-tile nodes.
//!
//! Nothing here is stored. Every function is a pure projection of the text,
//! block tree and relation index of one snapshot: it mutates nothing, keeps
//! no cache, never reaches the transaction driver, and runs no parse rule, so
//! it leaves every parse counter untouched.

use crate::ast::{Attributes, Bounds, Delimiter, Flavor, Flow, Kind, Node, Status};
use crate::event::{Event, Kind as Step, Name, Sort};
use crate::session::floor::{DefRun, FloorStats, ScopeStats};
use crate::session::text::{TextChunks, TextStore};
use crate::session::tree::{
    clone_shifted, BlockRecord, BlockTree, CloseTail, OpenHead, Spot, TileItem, TileNode,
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
        let chunks = self.store.chunks(bounds)?;
        let mut out = String::with_capacity(bounds.end - bounds.start);
        for chunk in chunks {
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

/// A container head and what the reader keeps of it.
struct Head {
    shown: ContainerHead,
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
            path: self.heads.into_iter().map(|head| head.shown).collect(),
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

/// The fields, anchor, attributes and node bounds of a container.
type Fields = (ContainerProps, Option<String>, Attributes, Bounds);

/// The node that peers side by side make together: a list, a table, a
/// fenced block.
struct Peers {
    /// The first of them.
    first: Spot,
    /// The node.
    bounds: Bounds,
    /// What they sum up to.
    floor: FloorStats,
    /// Whether the last of them is open where the tiles run out.
    open: bool,
    /// The identifier that a block identifier line after them gives.
    anchor: Option<String>,
}

/// How the peers of the scope at `depth` in a stretch sort for a
/// definition list: none when the stretch is all in one of them, and no
/// answer when the scope ends in the stretch.
fn sorts(scope: &ScopeStats, depth: usize) -> Option<DefRun> {
    scope.blocks_at(depth)?;
    Some(
        scope
            .floor_at(depth)
            .map(|floor| floor.defs)
            .unwrap_or_default(),
    )
}

/// Lookups over the block tree of one snapshot.
///
/// Each one is a walk over a stretch of items whose summary fits a rule:
/// stretches of tiles that fit whole are passed by their summary, so each
/// lookup is `O(log B)`.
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
        let level = narrow(depth);
        let run = self
            .tree
            .run_back(Spot { tile, item: 0 }, |scope| scope.min_depth > level);
        run.stop.map(|(spot, _)| spot)
    }

    /// The item that closes the container `open` opened in the scope at
    /// `depth`.
    fn close_of(&self, open: Spot, depth: usize) -> Option<Spot> {
        let level = narrow(depth);
        let from = Spot {
            tile: open.tile,
            item: open.item + 1,
        };
        let run = self.tree.run_ahead(from, |scope| scope.min_depth > level);
        run.stop.map(|(spot, _)| spot)
    }

    /// The next peer in the scope at `depth` after the item at `spot`,
    /// which is the last one of a peer.
    fn after(&self, spot: Spot, depth: usize) -> Option<Spot> {
        let from = Spot {
            tile: spot.tile,
            item: spot.item + 1,
        };
        let run = self
            .tree
            .run_ahead(from, |scope| scope.blocks_at(depth) == Some(0));
        let (found, piece) = run.stop?;
        piece
            .floor_at(depth)
            .is_some_and(FloorStats::has_peers)
            .then_some(found)
    }

    /// The peer in the scope at `depth` before item `item` of `tile`,
    /// which is in that scope: a node, or what opened a container.
    fn before(&self, tile: usize, item: usize, depth: usize) -> Option<Spot> {
        let run = self.tree.run_back(Spot { tile, item }, |scope| {
            scope.blocks_at(depth) == Some(0)
        });
        let (found, piece) = run.stop?;
        piece
            .floor_at(depth)
            .is_some_and(FloorStats::has_peers)
            .then_some(found)
    }

    /// The peer that the block identifier line at `spot` gives its
    /// identifier to: a list, callout or table with no anchor right before
    /// it, after a blank line.
    fn attaches(&self, spot: Spot, depth: usize) -> Option<Spot> {
        let past = Spot {
            tile: spot.tile,
            item: spot.item + 1,
        };
        let run = self.tree.run_back(past, |scope| {
            scope.blocks_at(depth).is_some_and(|blocks| blocks <= 1)
        });
        if !run.stats.floor_at(depth)?.anchored {
            return None;
        }
        self.before(spot.tile, spot.item, depth)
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

    /// Where the container that `open` opened in the scope at `depth`
    /// ends, whether a fence of its own closes it, and the item that
    /// closes it: what opens and what closes it tell, with nothing of
    /// what is between.
    fn closing(&self, open: Spot, depth: usize) -> Option<(usize, bool, Option<Spot>)> {
        let (base, item) = self.item(open)?;
        let Some(close) = self.close_of(open, depth) else {
            return Some((self.end, false, None));
        };
        let (stop, tail) = self.item(close)?;
        let whole = ScopeStats::of_item(depth, item)
            .combine(ScopeStats::of_item(depth + 1, tail), stop - base);
        let end = whole.floor.end.map_or(self.end, |end| base + end);
        Some((end, whole.floor.sealed, Some(close)))
    }

    /// The node that the peer at `spot` of the scope at `depth` is a part
    /// of with the peers it fuses with.
    fn peers(&self, spot: Spot, depth: usize) -> Option<Peers> {
        let one = |scope: &ScopeStats| scope.blocks_at(depth).is_some_and(|blocks| blocks <= 1);
        let past = Spot {
            tile: spot.tile,
            item: spot.item + 1,
        };
        let lead = self.tree.run_back(past, one);
        let (first, _) = self
            .tree
            .run_ahead(lead.cut, |scope| scope.blocks_at(depth) == Some(0))
            .stop?;
        let run = self.tree.run_ahead(first, one);
        let floor = *run.stats.floor_at(depth)?;
        let (base, item) = self.item(first)?;
        let start = base + item.start()?;
        let open = run.stats.exit_depth > narrow(depth);
        let end = if open {
            self.end
        } else {
            floor.end.map_or(start, |end| run.base + end)
        };
        let anchor = if floor.anchored {
            let last = self.before(run.cut.tile, run.cut.item, depth)?;
            match self.item(last)?.1 {
                TileItem::Node(TileNode::AnchorLine { id, .. }) => Some(id.clone()),
                _ => None,
            }
        } else {
            None
        };
        Some(Peers {
            first,
            bounds: Bounds::new(start, end.max(start)),
            floor,
            open,
            anchor,
        })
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

    /// Where the last peer of the stretch `run` of the scope at `depth`
    /// ends.
    fn run_end(&self, run: &crate::session::tree::Run, depth: usize) -> Option<usize> {
        if run.stats.exit_depth > narrow(depth) {
            return Some(self.end);
        }
        let end = run.stats.floor_at(depth)?.end?;
        Some(run.base + end)
    }

    /// The definition that the peer at `spot`, a definition or one more
    /// body of one, is in.
    fn definition_of(&self, spot: Spot, depth: usize) -> Option<DefInfo> {
        let bodies_of = |scope: &ScopeStats| {
            sorts(scope, depth).is_some_and(|run| run.terms == 0 && run.others == 0)
        };
        let one = |scope: &ScopeStats| {
            sorts(scope, depth).is_some_and(|run| run.terms <= 1 && run.others == 0)
        };
        let list = |scope: &ScopeStats| sorts(scope, depth).is_some_and(|run| run.others == 0);
        let (term, between) = match self.def_sort(spot)? {
            DefSort::Term { .. } => (spot, None),
            DefSort::Peer => {
                let run = self.tree.run_back(spot, bodies_of);
                let (term, _) = run.stop?;
                (term, Some(sorts(&run.stats, depth)?.bodies))
            }
        };
        let DefSort::Term {
            start,
            compact,
            bodies,
        } = self.def_sort(term)?
        else {
            return None;
        };
        let index = between.map_or(0, |between| bodies + between);
        let end = self
            .run_end(&self.tree.run_ahead(term, one), depth)
            .map_or(start, |end| end.max(start));
        // The list starts at its first definition: a body before that one
        // is of no definition.
        let lead = self.tree.run_back(term, list);
        let first = if sorts(&lead.stats, depth).is_some_and(|run| run.terms > 0) {
            let run = self.tree.run_ahead(lead.cut, |scope| {
                sorts(scope, depth).is_some_and(|run| run.terms == 0)
            });
            match self.def_sort(run.stop?.0)? {
                DefSort::Term { start, .. } => start,
                DefSort::Peer => return None,
            }
        } else {
            start
        };
        let whole = self
            .run_end(&self.tree.run_ahead(term, list), depth)
            .map_or(end, |whole| whole.max(end));
        Some(DefInfo {
            bounds: Bounds::new(start, end),
            compact,
            index,
            list: Bounds::new(first, whole.max(first)),
            first: first == start,
        })
    }

    /// The fields of the list `found`.
    fn list_fields(&self, found: &Peers) -> Option<ContainerProps> {
        let (flavor, start, delimiter) = match self.item(found.first)?.1 {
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
            }) => (*flavor, *start_value, *delimiter),
            _ => return None,
        };
        let loose = found.floor.loose || found.open && found.floor.tail_body.loose;
        Some(ContainerProps::List {
            flavor,
            start,
            delimiter,
            tight: !loose,
        })
    }

    /// The columns of the table `found`.
    fn columns(&self, found: &Peers) -> Option<Vec<Flow>> {
        match self.item(found.first)?.1 {
            TileItem::Node(TileNode::TableStart { columns, .. }) => Some(columns.clone()),
            TileItem::Node(TileNode::TableRow { node }) => {
                let cells = match &node.kind {
                    Kind::TableRow { cells } => cells.len(),
                    _ => 0,
                };
                Some(vec![Flow::None; cells])
            }
            _ => None,
        }
    }

    /// The fields, anchor and attributes of the fenced block `found`.
    fn code_fields(&self, found: &Peers) -> Option<(ContainerProps, Option<String>, Attributes)> {
        let TileItem::Node(TileNode::CodeFencedStart {
            info,
            language,
            is_formula,
            anchor,
            attributes,
            ..
        }) = self.item(found.first)?.1
        else {
            return None;
        };
        Some(if *is_formula {
            (ContainerProps::FormulaBlock, None, Attributes::default())
        } else {
            (
                ContainerProps::CodeBlock {
                    info: info.clone(),
                    language: language.clone(),
                    fenced: true,
                    closed: found.floor.sealed,
                },
                anchor.clone(),
                attributes.clone(),
            )
        })
    }

    /// The fields, anchor, attributes and node bounds of the callout, list
    /// item, directive or footnote that `open` opened in the scope at
    /// `depth`, and whether a fence of its own closes it.
    fn frame(&self, open: Spot, depth: usize) -> Option<(Fields, bool)> {
        let (base, item) = self.item(open)?;
        let TileItem::Open(head) = item else {
            return None;
        };
        let (mut end, sealed, close) = self.closing(open, depth)?;
        let (start, props, anchor, attributes) = match head {
            OpenHead::Callout {
                rel_start,
                variant,
                collapsed,
                anchor,
                attributes,
                ..
            } => {
                let mut anchor = anchor.clone();
                if anchor.is_none() {
                    if let Some((id, stop)) = close.and_then(|close| self.tail_anchor(close, depth))
                    {
                        anchor = Some(id);
                        end = stop;
                    }
                }
                (
                    base + rel_start,
                    ContainerProps::Callout {
                        variant: variant.clone(),
                        collapsed: *collapsed,
                    },
                    anchor,
                    attributes.clone(),
                )
            }
            OpenHead::ListItem {
                rel_start,
                status,
                anchor,
                ..
            } => {
                // The item ends before the blank lines that its list has
                // after it.
                if let Some((stop, TileItem::Close(CloseTail::ListItem { rel_item_end, .. }))) =
                    close.and_then(|close| self.item(close))
                {
                    end = stop + rel_item_end;
                }
                (
                    base + rel_start,
                    ContainerProps::ListItem { status: *status },
                    anchor.clone(),
                    Attributes::default(),
                )
            }
            OpenHead::Directive {
                rel_start,
                name,
                anchor,
                attributes,
                ..
            } => (
                base + rel_start,
                ContainerProps::Directive { name: name.clone() },
                anchor.clone(),
                attributes.clone(),
            ),
            OpenHead::Footnote { rel_start, label } => (
                base + rel_start,
                ContainerProps::Footnote {
                    label: label.clone(),
                },
                None,
                Attributes::default(),
            ),
            OpenHead::Definition { .. } | OpenHead::PeerDefBody { .. } => return None,
        };
        Some((
            (
                props,
                anchor,
                attributes,
                Bounds::new(start, end.max(start)),
            ),
            sealed,
        ))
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
        fields: Fields,
        outer: Option<u16>,
        extent: Bounds,
        heads: Option<u32>,
    ) -> u16 {
        let (props, anchor, attributes, bounds) = fields;
        self.plan.heads.push(Head {
            shown: ContainerHead {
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

    /// The head of the list of `marker` that the item at `at` of the
    /// current scope is in.
    fn list(&mut self, at: Spot, marker: u8, from: usize) -> Option<u16> {
        if let Some(Group::List(other, head)) = self.scope().group {
            if other == marker {
                return Some(head);
            }
        }
        let depth = self.scopes.len() - 1;
        let found = self.reader.peers(at, depth)?;
        let props = self.reader.list_fields(&found)?;
        let local = found.first.tile == self.tile;
        let outer = self.scope().frame;
        let head = self.head(
            (props, found.anchor, Attributes::default(), found.bounds),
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
                let Some((fields, _)) = reader.frame(open, depth) else {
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
                let Some((fields, sealed)) = reader.frame(open, depth) else {
                    return self.scopes.push(Scope::default());
                };
                let labels = usize::from(rel_label.is_some());
                let head = self.head(
                    fields,
                    outer,
                    Bounds::new(from, stop),
                    local.then_some(narrow_wide(labels)),
                );
                self.plan.heads[usize::from(head)].sealed = sealed;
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
                let Some((fields, _)) = reader.frame(open, depth) else {
                    return self.scopes.push(Scope::default());
                };
                self.head(fields, outer, Bounds::new(from, stop), local.then_some(0))
            }
            OpenHead::ListItem { marker, .. } => {
                let list = self.list(open, *marker, from);
                let (Some(list), Some((fields, _))) = (list, reader.frame(open, depth)) else {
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

    /// The table or fenced block that is open where the tile starts: the
    /// node that the last peer before the tile is a part of.
    fn carried(&mut self) {
        let reader = self.reader;
        let (table, code) = (self.rec.enters_table(), self.rec.enters_code());
        if !table && !code {
            return;
        }
        let depth = self.scopes.len() - 1;
        let outer = self.scope().frame;
        let start = Bounds::new(self.base, self.base);
        let Some(found) = reader
            .before(self.tile, 0, depth)
            .and_then(|last| reader.peers(last, depth))
        else {
            return;
        };
        if table {
            if let Some(columns) = reader.columns(&found) {
                let head = self.head(
                    (
                        ContainerProps::Table { columns },
                        found.anchor,
                        Attributes::default(),
                        found.bounds,
                    ),
                    outer,
                    start,
                    None,
                );
                let scope = self.scope();
                scope.group = Some(Group::Table(head));
                scope.last = Some(head);
            }
        } else if let Some((props, anchor, attributes)) = reader.code_fields(&found) {
            let head = self.head(
                (props, anchor, attributes, found.bounds),
                outer,
                start,
                None,
            );
            self.plan.heads[usize::from(head)].sealed = found.floor.sealed;
            let scope = self.scope();
            scope.group = Some(Group::Code(head));
            scope.last = Some(head);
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
                | CloseTail::Directive { rel_end, .. }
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
        let outer = head.shown.outer;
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
                let list = self.list(spot, *marker, from);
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
                    let final_one = index + 1 == bodies.len();
                    let end = if final_one {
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
                let head = self.body(
                    &info,
                    info.index,
                    list,
                    Bounds::new(from, end.max(from)),
                    None,
                );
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
                let end = self.base
                    + rows
                        .last()
                        .map_or(rel_span.end, Node::end)
                        .max(rel_span.end);
                let (bounds, anchor) = reader
                    .peers(spot, depth)
                    .map_or((Bounds::new(start, end), None), |found| {
                        (found.bounds, found.anchor)
                    });
                let table = self.head(
                    (
                        ContainerProps::Table {
                            columns: columns.clone(),
                        },
                        anchor,
                        Attributes::default(),
                        bounds,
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
                    // A row with no table before it is a table of its own.
                    let found = reader.peers(spot, depth);
                    let columns = found.as_ref().and_then(|found| reader.columns(found));
                    let (bounds, anchor) = found.map_or((Bounds::new(start, end), None), |found| {
                        (found.bounds, found.anchor)
                    });
                    let table = self.head(
                        (
                            ContainerProps::Table {
                                columns: columns.unwrap_or_default(),
                            },
                            anchor,
                            Attributes::default(),
                            bounds,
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
                // A block that goes on past the tile ends, and is closed,
                // where its last lines are.
                let found = if *finishes {
                    None
                } else {
                    reader.peers(spot, depth)
                };
                let (whole, sealed) = found.map_or((bounds, *fence_closed), |found| {
                    (found.bounds, found.floor.sealed)
                });
                let fields = if *is_formula {
                    (
                        ContainerProps::FormulaBlock,
                        None,
                        Attributes::default(),
                        whole,
                    )
                } else {
                    (
                        ContainerProps::CodeBlock {
                            info: info.clone(),
                            language: language.clone(),
                            fenced: true,
                            closed: sealed,
                        },
                        anchor.clone(),
                        attributes.clone(),
                        whole,
                    )
                };
                let code = self.head(fields, frame, bounds, Some(0));
                self.plan.heads[usize::from(code)].sealed = sealed;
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
                let end = rel_end
                    .map_or(self.cursor, |end| self.base + end)
                    .max(start);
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
                TileItem::Node(TileNode::ListItem { .. })
                | TileItem::Open(OpenHead::ListItem { .. }) => {
                    let found = reader.peers(peer, depth)?;
                    let props = reader.list_fields(&found)?;
                    Some((props, found.anchor, Attributes::default(), found.bounds))
                }
                TileItem::Node(TileNode::TableStart { .. } | TileNode::TableRow { .. }) => {
                    let found = reader.peers(peer, depth)?;
                    let columns = reader.columns(&found)?;
                    Some((
                        ContainerProps::Table { columns },
                        found.anchor,
                        Attributes::default(),
                        found.bounds,
                    ))
                }
                TileItem::Open(OpenHead::Callout { .. }) => {
                    reader.frame(peer, depth).map(|(fields, _)| fields)
                }
                _ => None,
            });
            fields.map(|fields| self.head(fields, frame, Bounds::new(start, end), None))
        };
        if let Some(head) = head {
            self.stretch(head, start, end);
            let head = &mut self.plan.heads[usize::from(head)];
            if head.shown.anchor.is_none() {
                head.shown.anchor = Some(id.to_string());
                head.bounds = Bounds::new(head.bounds.start, head.bounds.end.max(end));
            }
        }
        self.scope().last = None;
    }

    /// The plan, with what the end of the tile settles.
    fn done(mut self) -> Plan {
        let stop = self.stop();
        self.settle(stop);
        // What is open where the tile ends holds the rest of it.
        for index in 1..self.scopes.len() {
            let Some(frame) = self.scopes[index].frame else {
                continue;
            };
            let head = &self.plan.heads[usize::from(frame)];
            let start = head.extent.start;
            if let Some(outer) = head.shown.outer {
                if !self.plan.heads[usize::from(outer)].frame {
                    self.stretch(outer, start, stop);
                }
            }
        }
        // Each opener runs to the first content of its container.
        for at in 0..self.plan.heads.len() {
            let Some(opener) = self.plan.heads[at].shown.opener else {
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
                if other.shown.outer == Some(narrow(at)) {
                    end = end.min(other.extent.start);
                }
            }
            let start = head.bounds.start;
            self.plan.heads[at].shown.opener = Some(ContainerOpener {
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
    /// Whether it is of the block, and not of a region of text in it.
    block: bool,
    /// Whether it is in a fence of a block.
    fence: bool,
    /// How much containers with a prefix of their own it is in.
    frames: u16,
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
fn leaves(base: usize, events: &[Event], block: bool, units: &mut u32, list: &mut Vec<Leaf>) {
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
            let linked = block && event.link.is_some();
            if !linked && exit.point.index > event.point.index {
                list.push(Leaf {
                    bounds: Bounds::new(base + event.point.index, base + exit.point.index),
                    name: event.name,
                    unit,
                    block,
                    fence,
                    frames,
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
        leaves(base, &rec.block_events, true, &mut units, &mut list);
        for host in &rec.hosts {
            leaves(base, &host.data.sub_events, false, &mut units, &mut list);
        }
        list.sort_by_key(|leaf| leaf.bounds.start);

        // The forest in pre-order.
        let mut flat: Vec<Flat> = vec![];
        // Which of them are text: what the block presents as it is.
        let mut texts: Vec<bool> = vec![];
        let mut left: Vec<Visit> = plan.nodes.iter().rev().map(Visit::Enter).collect();
        while let Some(visit) = left.pop() {
            match visit {
                Visit::Enter(node) => {
                    left.push(Visit::Leave(flat.len()));
                    flat.push((node.span, 0, node.span));
                    texts.push(matches!(node.kind, Kind::Text { .. }));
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
            let within = open
                .iter()
                .rev()
                .find(|at| holds(flat[**at].0, bounds))
                .copied();
            let node = within.map(|at| TokenOwner::Node(narrow_wide(at)));
            let inner = |fits: fn(&Head) -> bool| {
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
                .or_else(|| inner(|_| true).map(TokenOwner::Container))
                .unwrap_or(TokenOwner::Tile);
            // A delimiter of the block in a text of it formed nothing: the
            // block refused it, and presents its bytes.
            let refused = leaf.block && within.is_some_and(|at| texts[at]);
            let class = match sort {
                Sort::Delimiter if refused => Class::Literal,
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
                            inner(|head| {
                                matches!(
                                    head.shown.props,
                                    ContainerProps::CodeBlock { .. } | ContainerProps::FormulaBlock
                                )
                            })
                        }
                        Name::DirectiveContainerSequence if leaf.fence => inner(|head| {
                            matches!(head.shown.props, ContainerProps::Directive { .. })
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
            let (first, close) = (members[from].1, members[to].1);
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
                    Some(Partner::Local(narrow_wide(close))),
                );
                tokens[close].class = mark(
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
            let (first, close) = (fences[from].1, fences[to].1);
            let found = &plan.heads[usize::from(head)];
            tokens[first].owner = TokenOwner::Container(head);
            tokens[close].owner = TokenOwner::Container(head);
            if from == to {
                let role = if found.shown.opener.is_some() {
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
                    Some(Partner::Local(narrow_wide(close))),
                );
                tokens[close].class = mark(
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
                let sort = core::mem::discriminant(&head.shown.props);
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
                                && core::mem::discriminant(&mate.shown.props) == sort
                        }
                        _ => false,
                    })
                    .map(|at| (other, narrow_wide(at)))
            }
        }
    }
}
