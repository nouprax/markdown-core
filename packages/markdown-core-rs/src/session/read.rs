//! Read-only derivations from one [`Snapshot`][crate::session::Snapshot]: text, tokens and per-tile nodes.
//!
//! Nothing here is stored. Every function is a pure projection of the text,
//! block tree and relation index of one snapshot: it mutates nothing, keeps
//! no cache, never reaches the transaction driver, and runs no parse rule, so
//! it leaves every parse counter untouched.

use crate::ast::{Attributes, Bounds, Delimiter, Flavor, Flow, Kind, Node, Status};
use crate::event::{Event, Kind as Step, Name, Sort};
use crate::session::drive::{Head, ScopeDriver, ScopeSink};
use crate::session::scope::{DefRun, ScopeStats, TileStats};
use crate::session::text::{TextChunks, TextStore};
use crate::session::tree::{
    clone_shifted, CloseTail, OpenHead, Spot, TileItem, TileNode, TileTree,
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
    /// that this tile is a share of: each one is in the one before it,
    /// outermost first.
    pub path: Vec<ContainerHead>,
    /// The complete nodes of this tile, in source order, with absolute
    /// spans: for each container of `path` that starts here, the nodes of
    /// its head ([`ContainerOpener::head_nodes`]), and then the nodes in
    /// the last container of `path`, or in the document when `path` is
    /// empty.
    pub nodes: Vec<Node>,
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
}

/// The start of a container, in the tile that holds it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ContainerOpener {
    /// From the start of the container to its first content in the tile.
    pub bounds: Bounds,
    /// How much nodes of [`TileNodes::nodes`] are this container's title,
    /// label, term or head, not its content.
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

/// The sink that lists the containers of one tile: they are a path, and
/// their nodes are the nodes of the tile in source order.
struct TileSink {
    /// Innermost first.
    heads: Vec<Head>,
}

impl ScopeSink for TileSink {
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

    fn push_peer(&mut self, head: Head, mut items: Vec<Node>, out: &mut Vec<Node>) {
        self.heads.push(head);
        out.append(&mut items);
    }
}

/// The sink that lists the containers of one tile, and keeps no node.
struct PathSink {
    /// Innermost first.
    heads: Vec<Head>,
}

impl ScopeSink for PathSink {
    type Item = ();

    fn map_node(&mut self, _: &Node, _: usize) {}

    fn name_node(&mut self, (): &mut (), _: &str, _: Bounds) {}

    fn push_peer(&mut self, head: Head, _: Vec<()>, _: &mut Vec<()>) {
        self.heads.push(head);
    }
}

/// The nodes and containers of one tile.
pub(crate) struct Plan {
    bounds: Bounds,
    heads: Vec<Head>,
    nodes: Vec<Node>,
    piece: Option<LeafPiece>,
}

impl Plan {
    /// The public form.
    pub(crate) fn into_nodes(self) -> TileNodes {
        TileNodes {
            bounds: self.bounds,
            path: self.heads.into_iter().map(|head| head.shown).collect(),
            nodes: self.nodes,
            piece: self.piece,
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

fn narrow(index: usize) -> u16 {
    u16::try_from(index).unwrap_or(u16::MAX)
}

fn narrow_wide(index: usize) -> u32 {
    u32::try_from(index).unwrap_or(u32::MAX)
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
    /// The identifier that a block identifier line after them gives.
    pub anchor: Option<String>,
}

/// How the peers of the scope at `depth` in a stretch sort for a
/// definition list: none when the stretch is all in one of them, and no
/// answer when the scope ends in the stretch.
fn sorts(scope: &TileStats, depth: usize) -> Option<DefRun> {
    scope.blocks_at(depth)?;
    Some(
        scope
            .scope_at(depth)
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
    /// Where the document's node ends.
    pub(crate) end: usize,
}

impl<'a> Reader<'a> {
    pub(crate) fn new(tree: &'a TileTree, end: usize) -> Self {
        Self { tree, end }
    }

    pub(crate) fn item(&self, spot: Spot) -> Option<(usize, &'a TileItem)> {
        let (base, rec) = self.tree.tile_at(spot.tile)?;
        rec.rel_items.get(spot.item).map(|item| (base, item))
    }

    /// The item that opened the container which is open at `depth` where
    /// `tile` starts.
    pub(crate) fn open_of(&self, tile: usize, depth: usize) -> Option<Spot> {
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

    /// The peer in the scope at `depth` before item `item` of `tile`,
    /// which is in that scope: a node, or what opened a container.
    fn before(&self, tile: usize, item: usize, depth: usize) -> Option<Spot> {
        let run = self.tree.run_back(Spot { tile, item }, |scope| {
            scope.blocks_at(depth) == Some(0)
        });
        let (found, piece) = run.stop?;
        piece
            .scope_at(depth)
            .is_some_and(ScopeStats::has_peers)
            .then_some(found)
    }

    /// The whole of the container at `index` of the path of `tile`.
    pub(crate) fn container(&self, tile: usize, index: usize) -> Option<Bounds> {
        self.tree.tile_at(tile)?;
        let mut sink = PathSink { heads: vec![] };
        ScopeDriver::run(self, tile..tile + 1, &mut sink);
        let at = sink.heads.len().checked_sub(index + 1)?;
        Some(sink.heads[at].bounds)
    }

    /// The nodes and containers of `tile`.
    pub(crate) fn plan(&self, tile: usize) -> Option<Plan> {
        let (base, rec) = self.tree.tile_at(tile)?;
        let mut sink = TileSink { heads: vec![] };
        let (metadata, content) = ScopeDriver::run(self, tile..tile + 1, &mut sink);
        // The containers came innermost first.
        let mut heads = sink.heads;
        heads.reverse();
        let mut nodes: Vec<Node> = metadata.into_iter().collect();
        nodes.extend(content);
        let piece = heads.iter_mut().find_map(|head| {
            head.literal.take().map(|literal| LeafPiece {
                bounds: head.extent,
                literal,
            })
        });
        // Each opener runs to the first content of its container: the
        // container in it, or the first node that is of no head.
        let count: u32 = heads
            .iter()
            .filter_map(|head| head.shown.opener)
            .map(|opener| opener.head_nodes)
            .sum();
        let content = nodes.get(count as usize).map(|node| node.span.start);
        for at in 0..heads.len() {
            let Some(opener) = heads[at].shown.opener else {
                continue;
            };
            let head = &heads[at];
            let next = heads
                .get(at + 1)
                .map(|other| other.extent.start)
                .or(content);
            let end = next.map_or(head.extent.end, |next| next.min(head.extent.end));
            let start = head.bounds.start;
            heads[at].shown.opener = Some(ContainerOpener {
                bounds: Bounds::new(start, end.max(start)),
                head_nodes: opener.head_nodes,
            });
        }
        Some(Plan {
            bounds: Bounds::new(base, base + rec.tile_bytes),
            heads,
            nodes,
            piece,
        })
    }

    /// Where the list item that `open` opened in the scope at `depth`
    /// ends: before the blank lines that its list has after it.
    pub(crate) fn item_end(&self, open: Spot, depth: usize) -> usize {
        match self
            .close_of(open, depth)
            .and_then(|close| self.item(close))
        {
            Some((stop, TileItem::Close(CloseTail::ListItem { rel_item_end, .. }))) => {
                stop + rel_item_end
            }
            _ => self.end,
        }
    }

    /// The run that the peer at `spot` of the scope at `depth` is a part
    /// of with the peers it fuses with, and the item after the run.
    pub(crate) fn peers(&self, spot: Spot, depth: usize) -> Option<(Whole<'a>, Spot)> {
        let one = |scope: &TileStats| scope.blocks_at(depth).is_some_and(|blocks| blocks <= 1);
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
        let scope = *run.stats.scope_at(depth)?;
        let (base, item) = self.item(first)?;
        let start = base + item.start()?;
        let open = run.stats.exit_depth > narrow(depth);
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
        let whole = Whole {
            first,
            item,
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

    /// Where the last peer of the stretch `run` of the scope at `depth`
    /// ends.
    fn run_end(&self, run: &crate::session::tree::Run, depth: usize) -> Option<usize> {
        if run.stats.exit_depth > narrow(depth) {
            return Some(self.end);
        }
        let end = run.stats.scope_at(depth)?.end?;
        Some(run.base + end)
    }

    /// The definition that the peer at `spot`, a definition or one more
    /// body of one, is in.
    pub(crate) fn definition_of(&self, spot: Spot, depth: usize) -> Option<DefInfo> {
        let bodies_of = |scope: &TileStats| {
            sorts(scope, depth).is_some_and(|run| run.terms == 0 && run.others == 0)
        };
        let one = |scope: &TileStats| {
            sorts(scope, depth).is_some_and(|run| run.terms <= 1 && run.others == 0)
        };
        let (term, between) = match self.def_sort(spot)? {
            DefSort::Term { .. } => (spot, None),
            DefSort::Peer => {
                let run = self.tree.run_back(spot, bodies_of);
                let (term, _) = run.stop?;
                (term, Some(sorts(&run.stats, depth)?.bodies))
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
            // The prefixes of a container can be in its share of the tile
            // and in what is after that: a tile holds one path of
            // containers, so nothing else is there.
            let reach = |head: &Head| Bounds::new(head.extent.start, plan.bounds.end);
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
                    .filter(|(_, head)| head.frame && holds(reach(head), bounds))
                    .map(|(at, _)| TokenOwner::Container(narrow(at)));
                let found = chain.by_ref().nth(usize::from(leaf.frames) - 1);
                found.or_else(|| {
                    node.is_none()
                        .then(|| {
                            plan.heads
                                .iter()
                                .enumerate()
                                .rev()
                                .find(|(_, head)| head.frame && holds(reach(head), bounds))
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
