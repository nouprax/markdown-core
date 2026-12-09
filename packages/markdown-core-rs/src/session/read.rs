//! Read-only derivations from one [`Snapshot`][crate::session::Snapshot]: text, tokens and per-tile nodes.
//!
//! Nothing here is stored. Every function is a pure projection of the text,
//! block tree and relation index of one snapshot: it mutates nothing, keeps
//! no cache, never reaches the transaction driver, and runs no parse rule, so
//! it leaves every parse counter untouched.

use crate::ast::{Bounds, Kind, Node};
use crate::event::{Name, Sort};
use crate::session::drive::{
    fuse_lines, fuse_tails, nest, push_node, set_openers, Head, NodeHead, Reader, ScopeDriver,
    ScopeSink, Seam,
};
use crate::session::scope::{Bares, Bytes, Lex, Spans, TokenRun, Tokens};
use crate::session::text::{TextChunks, TextStore};
use crate::session::tree::{
    clone_shifted, hosted, BareBracket, BareRole, Leaf, LeafLines, TileItem, TileNode, TileRecord,
    Units,
};
use crate::session::{SessionError, Unit, UnresolvedReference};
use crate::util::classes::{normalize_label, shortest_label};
use crate::util::constant::LINK_REFERENCE_SIZE_MAX;
use core::ops::Range;
use std::collections::BTreeMap;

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
        if bounds.start > bounds.end {
            return Err(SessionError::OutOfBounds {
                range: bounds,
                len: self.store.len_bytes(),
            });
        }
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
    /// The index of the other delimiter among the tokens that were read.
    Local(u32),
    /// The other delimiter is in this tile, outside the part of it that
    /// was read:
    /// [`Snapshot::partner_of`][crate::session::Snapshot::partner_of] finds
    /// it.
    Apart,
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
    /// The nodes that reach past what was read: the containers that hold
    /// nodes of this tile and reach past it or that this tile is a share
    /// of, and after them each node of the tile that a part of it is
    /// inside. Each one is in the one before it, outermost first.
    pub path: Vec<NodeHead>,
    /// The complete nodes of this tile, in source order, with absolute
    /// spans: for each container of `path` that starts here, the nodes of
    /// its head ([`crate::session::ContainerOpener::head_nodes`]), and then the nodes in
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

    fn push_peer(&mut self, head: Head, mut items: Vec<Node>, out: &mut Vec<Node>) {
        if head.whole {
            push_node(head, items, out);
        } else {
            self.heads.push(head);
            out.append(&mut items);
        }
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

fn narrow(index: usize) -> u16 {
    u16::try_from(index).unwrap_or(u16::MAX)
}

fn narrow_wide(index: usize) -> u32 {
    u32::try_from(index).unwrap_or(u32::MAX)
}

impl Reader<'_> {
    /// The whole of the container at `index` of the path of `tile`.
    pub(crate) fn container(&self, tile: usize, index: usize) -> Option<Bounds> {
        Some(self.around(self.pieces(tile)?).heads.get(index)?.bounds)
    }

    /// The nodes and containers of the stretch `pieces` of a tile.
    pub(crate) fn plan(&self, pieces: Range<usize>) -> Option<Plan> {
        let (base, _) = self.tree.tile_at(pieces.start)?;
        let bytes: usize = self
            .tree
            .records(pieces.start)
            .take(pieces.len())
            .map(|rec| rec.tile_bytes)
            .sum();
        let mut sink = TileSink { heads: vec![] };
        let nodes = ScopeDriver::run(self, pieces, &mut sink);
        // The containers came innermost first.
        let mut heads = sink.heads;
        heads.reverse();
        let piece = heads.iter_mut().find_map(|head| {
            head.literal.take().map(|literal| LeafPiece {
                bounds: head.extent,
                literal,
            })
        });
        set_openers(&mut heads, |at| nodes.get(at).map(|node| node.span.start));
        Some(Plan {
            bounds: Bounds::new(base, base + bytes),
            heads,
            nodes,
            piece,
        })
    }
}

/// Constructs of the text of a stretch that go on past one end of it, the
/// outermost first: each with the token that is its delimiter there. A
/// node of the text is two of them, the node and then its text, which has
/// no delimiter.
type Ends = Vec<(u32, Option<usize>)>;

/// The delimiters of raw text of a stretch that goes on past an end of
/// it: the token that closes what was open where the stretch starts, and
/// the token that opens what the stretch leaves open.
type Shared = (Option<usize>, Option<usize>);

/// A node of the forest of a tile: its span, the ordinal after its last
/// descendant, and the least span that holds it and its descendants (a
/// footnote in a citation starts before the citation).
type Flat = (Bounds, usize, Bounds);

enum Visit<'a> {
    Enter(&'a Node),
    Leave(usize),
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

/// What a leaf shows, from `base`: its place, its sort, and its name
/// where it is a delimiter (a line that a leaf keeps as written shows the
/// same whatever leaf that is, which is of the containers), and what of
/// the block and of the containers it is in.
type Shown = (usize, usize, (Sort, Option<Name>), bool, bool, u16);

fn shown(leaf: &Leaf, base: usize) -> Shown {
    let sort = leaf.name.sort();
    (
        leaf.bounds.start - base,
        leaf.bounds.end - base,
        (sort, (sort == Sort::Delimiter).then_some(leaf.name)),
        leaf.block,
        leaf.fence,
        leaf.frames,
    )
}

impl Reader<'_> {
    /// The leaf events of the stretch `pieces` of a tile, in source order:
    /// those of each piece, with text that a piece ends in and the next
    /// goes on with as one leaf.
    ///
    /// A node of the text of a paragraph that a run of one piece opens and
    /// a run of another closes is one construct. Those that are open where
    /// the stretch starts are told too, and those that it leaves open.
    fn leaves(&self, pieces: Range<usize>) -> Option<(Vec<Leaf>, Units)> {
        let ((Bytes(mut base), before), mut raw, _) =
            self.tree.before::<(Bytes, Spans)>(pieces.start)?;
        let mut list: Vec<Leaf> = vec![];
        // Raw text that is open where a piece starts holds lines of it as
        // they are written: the piece that opened it tells what it is.
        let mut units = Units::within(before.spans.opens);
        let mut opener: Option<&TileRecord> = None;
        for (index, rec) in self
            .tree
            .records(pieces.start)
            .take(pieces.len())
            .enumerate()
        {
            let seam = list.len();
            if raw && opener.is_none() && rec.veiled().is_some() {
                opener = self
                    .raw_opener(pieces.start + index)
                    .and_then(|at| self.tree.tile_at(at))
                    .map(|(_, rec)| &**rec);
            }
            rec.leaves(base, opener.filter(|_| raw), &mut units, &mut list);
            let seen = rec.cached_stats.lex(raw);
            raw = seen.open;
            if seen.shared.opens > 0 {
                opener = Some(&**rec);
            } else if !raw {
                opener = None;
            }
            base += rec.tile_bytes;
            if seam == 0 || seam == list.len() {
                continue;
            }
            if list[seam - 1].fuses(&list[seam]) {
                list[seam - 1].bounds.end = list[seam].bounds.end;
                list.remove(seam);
            }
        }
        Some((list, units))
    }

    /// Whether the pieces `here` of a tile read by their own as the pieces
    /// `there` of a tile of `other` do, however each stretch is cut: its
    /// nodes, its share of a fenced block and its leaves, each from where
    /// the stretch starts.
    pub(crate) fn reads_as(
        &self,
        here: Range<usize>,
        other: &Reader<'_>,
        there: Range<usize>,
    ) -> bool {
        if here.is_empty() || there.is_empty() || self.ends_apart(&here, other, &there) {
            return false;
        }
        let (Some(one), Some(two)) = (self.plan(here.clone()), other.plan(there.clone())) else {
            return false;
        };
        let (Some((left, _)), Some((right, _))) = (self.leaves(here), other.leaves(there)) else {
            return false;
        };
        let (from, to) = (one.bounds.start, two.bounds.start);
        let share = |plan: &Plan, base: usize| {
            plan.piece.as_ref().map(|piece| {
                (
                    piece.bounds.start - base,
                    piece.bounds.end - base,
                    piece.literal.clone(),
                )
            })
        };
        // A construct is told by its first leaf: how the constructs of a
        // tile are counted turns on how the tile is cut. A lone mark pairs
        // with none, and tells none: the node that holds it is told by the
        // nodes (a pipe that a row is cut after closes the cell before it,
        // and opens the cell after it where the row reads on).
        let firsts = |list: &[Leaf]| -> Vec<Option<usize>> {
            let mut seen = std::collections::BTreeMap::new();
            list.iter()
                .enumerate()
                .map(|(index, leaf)| {
                    (leaf.unit > 0 && leaf.name.sort() != Sort::Lone)
                        .then(|| *seen.entry(leaf.unit).or_insert(index))
                })
                .collect()
        };
        let (ones, twos) = (firsts(&left), firsts(&right));
        // The nodes of the tile that starts first are moved to the other.
        let moved = |nodes: &[Node], shift: usize| -> Vec<Node> {
            nodes
                .iter()
                .map(|node| clone_shifted(node, shift).0)
                .collect()
        };
        one.bounds.end - from == two.bounds.end - to
            && share(&one, from) == share(&two, to)
            && left.len() == right.len()
            && ones == twos
            && left
                .iter()
                .zip(&right)
                .all(|(one, two)| shown(one, from) == shown(two, to))
            && Node::alike(
                moved(&one.nodes, to.saturating_sub(from)),
                moved(&two.nodes, from.saturating_sub(to)),
            )
    }

    /// Whether the stretch `here` and the stretch `there` of `other` show
    /// apart without reading the whole of either: in how long they are,
    /// or in the leaves of their first pieces before either piece ends, or
    /// in those of their last pieces after either starts. Two stretches
    /// that do read apart however the rest is cut (`O(log B + piece)`).
    /// The leaf that a piece ends in and the one it starts with are not
    /// told: the piece beside may go on with it.
    fn ends_apart(&self, here: &Range<usize>, other: &Reader<'_>, there: &Range<usize>) -> bool {
        // Where piece `piece` is, and its leaves but those at the side
        // that goes on into the stretch.
        let piece = |reader: &Reader<'_>, piece: usize, last: bool| {
            let (start, rec) = reader.tree.tile_at(piece)?;
            let (mut list, _) = reader.leaves(piece..piece + 1)?;
            if last {
                list.reverse();
            }
            list.pop();
            Some((Bounds::new(start, start + rec.tile_bytes), list))
        };
        let ends = |reader: &Reader<'_>, pieces: &Range<usize>| {
            let (start, _) = reader.tree.tile_at(pieces.start)?;
            let (from, rec) = reader.tree.tile_at(pieces.end - 1)?;
            Some((start, from + rec.tile_bytes))
        };
        let (Some((from, one_end)), Some((to, two_end))) = (ends(self, here), ends(other, there))
        else {
            return false;
        };
        if one_end - from != two_end - to {
            return true;
        }
        let side = |last: bool| {
            let (Some((one, ones)), Some((two, twos))) = (
                piece(self, if last { here.end - 1 } else { here.start }, last),
                piece(other, if last { there.end - 1 } else { there.start }, last),
            ) else {
                return false;
            };
            // Each leaf is told from the end of the stretch that it is at.
            let (most, one_base, two_base) = if last {
                (
                    (one_end - one.start).min(two_end - two.start),
                    one_end,
                    two_end,
                )
            } else {
                ((one.end - from).min(two.end - to), from, to)
            };
            let told = |list: &[Leaf], base: usize| -> Vec<Shown> {
                list.iter()
                    .map(|leaf| {
                        if last {
                            let mut seen = shown(leaf, leaf.bounds.start);
                            (seen.0, seen.1) = (base - leaf.bounds.end, base - leaf.bounds.start);
                            seen
                        } else {
                            shown(leaf, base)
                        }
                    })
                    .take_while(|seen| seen.1 < most)
                    .collect()
            };
            let (ones, twos) = (told(&ones, one_base), told(&twos, two_base));
            ones.iter().zip(&twos).any(|(one, two)| one != two)
        };
        side(false) || side(true)
    }

    /// The plan and the tokens of the stretch `pieces` of a tile.
    pub(crate) fn read(&self, pieces: Range<usize>) -> Option<(Plan, Vec<Token>)> {
        self.scan(pieces).map(|(plan, tokens, ..)| (plan, tokens))
    }

    /// The plan and the tokens of the stretch `pieces` of a tile, and the
    /// constructs of its text that go on past it, with the token of each
    /// that is its one delimiter in the stretch: those that were open
    /// where the stretch starts, and those that it leaves open, the
    /// outermost first.
    #[allow(clippy::too_many_lines)]
    fn scan(&self, pieces: Range<usize>) -> Option<(Plan, Vec<Token>, [Ends; 2], Shared)> {
        let plan = self.plan(pieces.clone())?;
        let (list, units) = self.leaves(pieces.clone())?;
        let mut ends: [Ends; 2] = [
            units.before.iter().map(|unit| (*unit, None)).collect(),
            units.open.iter().map(|unit| (*unit, None)).collect(),
        ];
        // The cite of a key that ends a piece has its delimiters in the
        // pieces after, where its bracket is: none of its pair is before
        // a stretch that starts with the bracket, and none after one that
        // ends with the key. It is the innermost node that is open there,
        // and two constructs.
        let mute = |piece: usize| self.tree.tile_at(piece).map(|(_, rec)| rec.mute());
        if mute(pieces.start).is_some_and(|mute| mute.0) {
            ends[0].truncate(ends[0].len().saturating_sub(2));
        }
        if mute(pieces.end - 1).is_some_and(|mute| mute.1) {
            ends[1].truncate(ends[1].len().saturating_sub(2));
        }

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
                                    head.shown.shell.kind,
                                    Kind::CodeBlock { .. } | Kind::FormulaBlock { .. }
                                )
                            })
                        }
                        Name::DirectiveContainerSequence if leaf.fence => inner(|head| {
                            matches!(head.shown.shell.kind, Kind::DirectiveBlock { .. })
                        }),
                        Name::CommentSequence | Name::FrontmatterSequence if leaf.fence => {
                            inner(|head| {
                                matches!(
                                    head.shown.shell.kind,
                                    Kind::Comment { .. } | Kind::Metadata { .. }
                                )
                            })
                        }
                        Name::HtmlCommentSequence if leaf.block => inner(|head| {
                            matches!(
                                head.shown.shell.kind,
                                Kind::HtmlBlock { .. } | Kind::Comment { .. }
                            )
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
        let mut shared: Shared = (None, None);
        members.sort_by_key(|(unit, _)| *unit);
        let mut from = 0;
        while from < members.len() {
            let unit = members[from].0;
            let mut to = from;
            while to + 1 < members.len() && members[to + 1].0 == unit {
                to += 1;
            }
            let (first, close) = (members[from].1, members[to].1);
            // A construct of the text that goes on past the stretch has
            // its other delimiter there.
            // A node is two constructs, and has its delimiters in the
            // first: its text has none of a pair that the stretch cuts.
            let place = |ends: &Ends| {
                ends.iter()
                    .position(|(other, _)| *other == unit)
                    .filter(|place| (ends.len() - place).is_multiple_of(2))
            };
            let (starts, stops) = (place(&ends[0]), place(&ends[1]));
            let raw = (units.lead == Some(unit), units.span == Some(unit));
            if raw.0 || raw.1 {
                // Raw text has its other delimiter in the piece that
                // opens it, or in the one that closes it.
                for (_, at) in &members[from..=to] {
                    tokens[*at].class = mark(MarkRole::Inner, MarkState::Paired, None);
                }
                if raw == (true, false) {
                    tokens[close].class =
                        mark(MarkRole::Close, MarkState::Paired, Some(Partner::Apart));
                    shared.0 = Some(close);
                }
                if raw == (false, true) {
                    tokens[first].class =
                        mark(MarkRole::Open, MarkState::Paired, Some(Partner::Apart));
                    shared.1 = Some(first);
                }
            } else if starts.is_some() || stops.is_some() {
                for (_, at) in &members[from..=to] {
                    tokens[*at].class = mark(MarkRole::Inner, MarkState::Paired, None);
                }
                // One that goes on before the stretch and after it has
                // neither end here.
                if let (Some(level), None) = (starts, stops) {
                    tokens[close].class =
                        mark(MarkRole::Close, MarkState::Paired, Some(Partner::Apart));
                    ends[0][level].1 = Some(close);
                }
                if let (None, Some(level)) = (starts, stops) {
                    tokens[first].class =
                        mark(MarkRole::Open, MarkState::Paired, Some(Partner::Apart));
                    ends[1][level].1 = Some(first);
                }
            } else if from == to || unit == 0 {
                // A lone fence opened a block that nothing closes, and
                // HTML that nothing closes as a comment has no sequence
                // of one.
                for (_, at) in &members[from..=to] {
                    let leaf = &list[*at];
                    if leaf.fence {
                        tokens[*at].class = mark(MarkRole::Open, MarkState::Unclosed, None);
                    } else if leaf.block && leaf.name == Name::HtmlCommentSequence {
                        tokens[*at].class = Class::Content;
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
                tokens[first].class = if matches!(found.shown.shell.kind, Kind::HtmlBlock { .. }) {
                    // HTML that is no comment has no sequence of one.
                    Class::Content
                } else if found.shown.closed {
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
        Some((plan, tokens, ends, shared))
    }

    /// What the text of the piece `piece` comes to, as it reads where it
    /// is (`O(log B)`).
    fn own(&self, piece: usize) -> Option<&Lex> {
        let ((), raw, rec) = self.tree.before(piece)?;
        Some(rec.cached_stats.lex(raw))
    }

    /// How much tokens are before the first token of the piece `rec`,
    /// with the pieces of the document read as one: `before` are the
    /// tokens of the pieces before it, and `raw` tells that raw text is
    /// open where it starts.
    fn tokens_to((before, raw): (TokenRun, bool), rec: &TileRecord) -> usize {
        let own = rec.cached_stats.lex(raw).tokens;
        before.count - usize::from(before.fuses(own))
    }

    /// How much tokens are before the first token of the piece `piece`,
    /// with the pieces of the document read as one (`O(log B)`).
    fn tokens_before(&self, piece: usize) -> Option<usize> {
        let (Tokens(before), raw, rec) = self.tree.before(piece)?;
        Some(Self::tokens_to((before, raw), rec))
    }

    /// Which of the tokens of the tile whose first piece is `first` the
    /// first token of the piece at `piece` is.
    fn token_base(&self, first: usize, piece: usize) -> Option<usize> {
        Some(self.tokens_before(piece)? - self.tokens_before(first)?)
    }

    /// The piece of `tile` that holds its token `token`, and which of the
    /// tokens of the piece, read alone, that one is: the tokens of the
    /// pieces before it are counted in the summaries of the tree.
    fn token_piece(&self, tile: usize, token: usize) -> Option<(usize, usize)> {
        let pieces = self.pieces(tile)?;
        let from = self.tokens_before(pieces.start)?;
        let (piece, before, raw, rec) = self.tree.past_tokens(from + token)?;
        let base = Self::tokens_to((before, raw), rec) - from;
        (pieces.contains(&piece) && base <= token).then(|| (piece, token - base))
    }

    /// The tile and the token of the delimiter that token `token` of
    /// `tile` pairs with. A delimiter and its partner in the tile are in
    /// one piece, or each in the piece that the summaries of the tree
    /// tell, and the one at the other end of a container is in the piece
    /// that the container starts or ends in: no other piece is read.
    pub(crate) fn partner_of(&self, tile: usize, token: u32) -> Option<(usize, u32)> {
        let (piece, at) = self.token_piece(tile, token as usize)?;
        let (plan, tokens, [starts, stops], shared) = self.scan(piece..piece + 1)?;
        let Class::Delimiter(found) = tokens.get(at)?.class else {
            return None;
        };
        match found.partner? {
            Partner::Local(other) => {
                let base = token as usize - at;
                Some((tile, narrow_wide(base + other as usize)))
            }
            Partner::Apart if shared.0 == Some(at) || shared.1 == Some(at) => {
                // Raw text is in no other: the last piece before that
                // opens raw text opens it, and the first one after that
                // closes raw text closes it.
                let (far, found) = if shared.0 == Some(at) {
                    let far = self.raw_opener(piece)?;
                    (far, self.scan(far..far + 1)?.3 .1?)
                } else {
                    let far = self.raw_closer(piece)?;
                    (far, self.scan(far..far + 1)?.3 .0?)
                };
                let first = self.pieces(tile)?;
                let base = self.token_base(first.start, far)?;
                first
                    .contains(&far)
                    .then(|| (tile, narrow_wide(base + found)))
            }
            Partner::Apart => {
                // The node is one of those open at an end of the piece:
                // the piece that holds its other end holds it as one of
                // those open at its other end.
                let level = |ends: &Ends| {
                    let place = ends.iter().position(|(_, token)| *token == Some(at))?;
                    Some((ends.len() - 1 - place) / 2)
                };
                // The delimiter of one of the last `own` nodes of `ends`.
                let token = |ends: &Ends, own: usize, rank: usize| {
                    ends.get(2 * (ends.len() / 2 + rank).checked_sub(own)?)?.1
                };
                let (far, found) = match found.role {
                    MarkRole::Close => {
                        let (far, rank) = self.opener(piece, level(&starts)?)?;
                        let (_, _, [_, ends], _) = self.scan(far..far + 1)?;
                        let own = self.own(far)?.paired.opens as usize;
                        (far, token(&ends, own, rank)?)
                    }
                    MarkRole::Open => {
                        let (far, rank) = self.closer(piece, level(&stops)?)?;
                        let (_, _, [ends, _], _) = self.scan(far..far + 1)?;
                        let own = self.own(far)?.paired.closes as usize;
                        (far, token(&ends, own, rank)?)
                    }
                    MarkRole::Inner => return None,
                };
                let first = self.pieces(tile)?;
                let base = self.token_base(first.start, far)?;
                first
                    .contains(&far)
                    .then(|| (tile, narrow_wide(base + found)))
            }
            Partner::Container(head) => {
                let head = plan.heads.get(usize::from(head))?;
                let at = match found.role {
                    MarkRole::Open => head.bounds.end.checked_sub(1)?,
                    MarkRole::Close => head.bounds.start,
                    MarkRole::Inner => return None,
                };
                let (piece, _, _) = self.tree.tile_at_byte(at)?;
                let other = self.tree.tile_of(piece)?;
                let (far, list) = self.read(piece..piece + 1)?;
                let sort = core::mem::discriminant(&head.shown.shell.kind);
                let base = self.token_base(self.pieces(other)?.start, piece)?;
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
                                && core::mem::discriminant(&mate.shown.shell.kind) == sort
                        }
                        _ => false,
                    })
                    .map(|at| (other, narrow_wide(base + at)))
            }
        }
    }
}

/// A pair of brackets of no construct ([`BareBracket`]), in the bytes of
/// the document: its `[`, whether that is plain, its `]`, whether its `[`
/// is that of an image, and whether the pair could be a link or an image
/// at all ([`BareRole::Open`]).
#[derive(Clone, Copy)]
#[allow(clippy::struct_excessive_bools)]
struct BarePair {
    open: Bounds,
    plain: bool,
    caret: bool,
    close: Bounds,
    embed: bool,
    link: bool,
}

/// A run of tiles that brackets span, and the unresolved references of
/// it: each whole and its label ([`Reader::unresolved_around`]).
type Run = (Range<usize>, Vec<UnresolvedReference>);

/// The pairs of `brackets`, which are in order, the inner first: each in
/// the order of its `]`, which is the order the parser tells them in. And
/// the inline notes, from `^[` to `]`: one stack pairs the brackets of
/// both, as they nest. And where the links that formed start. The brackets are those of a run whose brackets of
/// no construct balance, which ends at `end`: a note may start before it,
/// and its `]` is none then, or end after it, and it ends at `end` then.
/// A note around a pair is no wall either way ([`Walls::block`]).
fn bare_pairs(brackets: &[BareBracket], end: usize) -> (Vec<BarePair>, Vec<Bounds>, Vec<usize>) {
    let (mut out, mut notes, mut open, mut links) = (vec![], vec![], vec![], vec![]);
    for bracket in brackets {
        match bracket.role {
            BareRole::Open { .. } | BareRole::NoteOpen => open.push(*bracket),
            BareRole::Link => links.push(bracket.span.start),
            BareRole::Close => {
                if let Some(&BareBracket {
                    span,
                    role:
                        BareRole::Open {
                            plain,
                            embed,
                            link,
                            caret,
                        },
                }) = open.last()
                {
                    open.pop();
                    out.push(BarePair {
                        open: span,
                        plain,
                        caret,
                        close: bracket.span,
                        embed,
                        link,
                    });
                }
            }
            BareRole::NoteClose => {
                if let Some(&BareBracket {
                    span,
                    role: BareRole::NoteOpen,
                }) = open.last()
                {
                    open.pop();
                    notes.push(Bounds::new(span.start, bracket.span.end));
                }
            }
        }
    }
    notes.extend(
        open.into_iter()
            .filter(|bracket| bracket.role == BareRole::NoteOpen)
            .map(|bracket| Bounds::new(bracket.span.start, end)),
    );
    (out, notes, links)
}

/// What tells whether a link that formed in the text of a pair walls it
/// off ([`Walls`]), over `pairs`, the inline notes `notes`, and the links
/// that formed, which start at `links`: those are formed whatever is
/// defined.
fn walls_of(pairs: &[BarePair], mut notes: Vec<Bounds>, links: &[usize]) -> Walls {
    let mut starts: Vec<usize> = pairs.iter().map(|pair| pair.open.start).collect();
    starts.extend(links);
    starts.sort_unstable();
    notes.sort_by_key(|note| (note.start, core::cmp::Reverse(note.end)));
    // The innermost note that holds each start: notes nest, so the open
    // ones are a stack.
    let (mut open, mut next): (Vec<Bounds>, usize) = (vec![], 0);
    let mut inner = Vec::with_capacity(starts.len());
    for at in &starts {
        while next < notes.len() && notes[next].start <= *at {
            while open.last().is_some_and(|top| top.end <= notes[next].start) {
                open.pop();
            }
            open.push(notes[next]);
            next += 1;
        }
        while open.last().is_some_and(|top| top.end <= *at) {
            open.pop();
        }
        inner.push(open.last().copied());
    }
    let size = starts.len().next_power_of_two();
    let mut walls = Walls {
        starts,
        inner,
        size,
        least: vec![usize::MAX; 2 * size],
    };
    for at in links {
        walls.set(*at, true);
    }
    walls
}

/// The links that formed, by where each starts, and for each the start of
/// the innermost inline note that holds it: a link in the text of a pair
/// walls the pair off but where a note in that text holds it. The least
/// such start over the links in a stretch is kept for each stretch of a
/// tree, so that a pair asks in `O(log n)`, whatever the count of links
/// and notes in its text.
struct Walls {
    /// Where each pair starts, in order.
    starts: Vec<usize>,
    /// The innermost note that holds each of `starts`.
    inner: Vec<Option<Bounds>>,
    size: usize,
    /// For each node of the tree over `starts`, the least start of the
    /// innermost note of the links under it that formed, 0 for one in no
    /// note, and `usize::MAX` where none formed.
    least: Vec<usize>,
}

impl Walls {
    /// Mark the link that starts at `at` as formed, or as not.
    fn set(&mut self, at: usize, formed: bool) {
        let index = self.starts.partition_point(|start| *start < at);
        let value = if formed {
            self.inner[index].map_or(0, |note| note.start)
        } else {
            usize::MAX
        };
        let mut node = self.size + index;
        self.least[node] = value;
        while node > 1 {
            node /= 2;
            self.least[node] = self.least[2 * node].min(self.least[2 * node + 1]);
        }
    }

    /// Whether a link that formed is in the text of `pair`, and in no
    /// inline note of that text, which would wall it off: a link holds no
    /// link.
    fn block(&self, pair: &BarePair) -> bool {
        let from = self.starts.partition_point(|start| *start < pair.open.end);
        let to = self
            .starts
            .partition_point(|start| *start < pair.close.start);
        let (mut low, mut top) = (from + self.size, to + self.size);
        let mut least = usize::MAX;
        while low < top {
            if low % 2 == 1 {
                least = least.min(self.least[low]);
                low += 1;
            }
            if top % 2 == 1 {
                top -= 1;
                least = least.min(self.least[top]);
            }
            low /= 2;
            top /= 2;
        }
        // A note that starts in the text holds the link in the text.
        least < pair.open.end
    }
}

/// What a pair of brackets of no construct would be, were its label
/// defined: a full or a collapsed reference with the pair after it, or a
/// shortcut one alone.
struct Sense {
    /// The normalized label.
    key: String,
    label: Bounds,
    /// The pair after it whose brackets are of the reference.
    next: Option<usize>,
}

impl Reader<'_> {
    /// The brackets of no construct of the pieces `pieces`, and the
    /// brackets of their inline notes, in the bytes of the document and in
    /// order: what the hosts of the pieces recorded, with no node made.
    /// The summary of the tree tells which pieces have any ([`Bares`]), so
    /// the others are passed (`O(log B)` a piece that has).
    fn bare_in(&self, pieces: Range<usize>) -> Option<Vec<BareBracket>> {
        let mut out = vec![];
        for (piece, raw) in self.tree.bare_pieces(pieces) {
            let (base, rec) = self.tree.tile_at(piece)?;
            // Raw text that is open where the piece starts, and that the
            // piece closes none of, holds the lines of its first leaf as
            // they are written: no bracket of theirs is one.
            let veiled = rec
                .veiled()
                .filter(|_| raw && rec.cached_stats.lex(raw).open)
                .map(|(_, node)| node);
            // A row of a table has no cell past the columns of its head:
            // the text of one is in no node of the piece.
            let room = rec
                .hosts
                .iter()
                .any(|host| host.in_table_cell && !host.data.bare.is_empty())
                .then(|| self.tree.room(piece));
            for host in &rec.hosts {
                if host.data.bare.is_empty()
                    || veiled.is_some_and(|node| hosted(node, host))
                    || room.is_some_and(|room| !rec.lands(host, room))
                {
                    continue;
                }
                out.extend(host.data.bare.iter().map(|bracket| BareBracket {
                    span: Bounds::new(base + bracket.span.start, base + bracket.span.end),
                    role: bracket.role,
                }));
            }
        }
        Some(out)
    }

    /// The full and collapsed references that no definition resolves and
    /// that have bytes in `tile`, each whole and its label, in source
    /// order: two pairs of brackets of no construct side by side that a
    /// definition of the label would make a link or an image of
    /// ([`Reader::unresolved_around`]).
    pub(crate) fn unresolved_in(&self, tile: usize) -> Option<Vec<UnresolvedReference>> {
        let pieces = self.pieces(tile)?;
        let (from, _) = self.tree.tile_at(pieces.start)?;
        let (end, rec) = self.tree.tile_at(pieces.end - 1)?;
        self.unresolved_at(tile, Bounds::new(from, end + rec.tile_bytes))
    }

    /// The tiles that the brackets of `tile` span, and the unresolved
    /// references of those tiles, in source order ([`Reader::unresolved_in`]):
    /// each bracket of those tiles pairs in them, so that the tiles of one
    /// such run tell the same and a pass over all of them reads each run once.
    ///
    /// The summary of the tree counts the brackets of each stretch, and
    /// those of them that find no partner in it ([`Bares`]): a tile with
    /// none is told in `O(log B)`, and the run of one with some is found
    /// and read in `O(log B)` a piece that has some. A pair can span lines,
    /// and a paragraph is a tile a line: the tiles before are taken while a
    /// `]` finds no `[`, and those after while a `[` finds no `]`; the
    /// brackets of a text balance, so no tile past what they span is read.
    ///
    /// A definition makes links of each reference with its label, as the
    /// parser reads them, the inner first: one that a pair before took as
    /// its label is none, and neither is one around a link but an image.
    /// So the pairs are read again for each label, with the others none.
    pub(crate) fn unresolved_around(&self, tile: usize) -> Option<Run> {
        let pieces = self.pieces(tile)?;
        let mut tiles = tile..tile + 1;
        let pieces = self.balanced(pieces, false, |piece| {
            let other = self.tree.tile_of(piece)?;
            tiles = tiles.start.min(other)..tiles.end.max(other + 1);
            self.pieces(other)
        })?;
        Some((tiles, self.unresolved_of(pieces)?))
    }

    /// The unresolved references of `tile` that meet `part`, which is in
    /// it, in source order: those of [`Reader::unresolved_in`] that meet
    /// it. The pieces that hold `part` are taken, with those that their
    /// brackets span, those of the pairs around them, and those of pairs
    /// side by side with them, and no more: `O(log B + part)` a level of
    /// pairs around the part, and a piece with brackets that they hold.
    pub(crate) fn unresolved_at(
        &self,
        tile: usize,
        part: Bounds,
    ) -> Option<Vec<UnresolvedReference>> {
        let pieces = self.pieces_in(tile, part)?;
        let tiles = self.pieces(tile)?;
        let pieces = self.balanced(pieces, true, |piece| Some(piece..piece + 1))?;
        let (from, _) = self.tree.tile_at(tiles.start)?;
        let (last, rec) = self.tree.tile_at(tiles.end - 1)?;
        let within = Bounds::new(from, last + rec.tile_bytes);
        let mut out = self.unresolved_of(pieces)?;
        out.retain(|found| {
            found.whole.start < within.end
                && within.start < found.whole.end
                && found.whole.start <= part.end
                && part.start <= found.whole.end
        });
        Some(out)
    }

    /// `pieces`, with those that `more` gives for each piece that a bracket
    /// of theirs pairs in, till every bracket of no construct of them pairs
    /// among them. The summary of the tree counts the brackets of each
    /// stretch, and those that find no partner in it ([`Bares`]): the
    /// pieces with none are passed (`O(log B)` a piece that has some).
    /// With `beside`, the pairs around them are taken too, and a pair right
    /// before or after them, which could be the label of a pair of theirs
    /// or take one as its own: `O(log B)` a level of pairs around them.
    fn balanced(
        &self,
        mut pieces: Range<usize>,
        beside: bool,
        mut more: impl FnMut(usize) -> Option<Range<usize>>,
    ) -> Option<Range<usize>> {
        loop {
            let sum: Bares = self.tree.sum_as(pieces.clone());
            if sum.unresolved == 0 && !beside {
                return Some(pieces);
            }
            let piece = if sum.balance.closes > 0 {
                self.tree.bare_back(pieces.start, sum.balance.closes)
            } else if sum.balance.opens > 0 {
                self.tree.bare_ahead(pieces.end, sum.balance.opens)
            } else if beside {
                // A pair right beside them, or the nearest pair around
                // them: each recorded bracket pairs, so the first `[`
                // before them that they leave open holds them.
                self.beside(&pieces)
                    .or_else(|| self.tree.bare_back(pieces.start, 1))
            } else {
                None
            };
            let Some(piece) = piece else {
                return Some(pieces);
            };
            let add = more(piece)?;
            pieces = pieces.start.min(add.start)..pieces.end.max(add.end);
        }
    }

    /// The piece right before `pieces` or right after them whose bracket
    /// is side by side with one of theirs: a `]` that ends where they
    /// start and a `[` that their first bracket is, or a `]` that their
    /// last bracket is and a `[` that starts where they end.
    fn beside(&self, pieces: &Range<usize>) -> Option<usize> {
        let (from, _) = self.tree.tile_at(pieces.start)?;
        let (last, rec) = self.tree.tile_at(pieces.end - 1)?;
        let to = last + rec.tile_bytes;
        let bare = |piece: usize| self.bare_in(piece..piece + 1).unwrap_or_default();
        let opens = |one: &BareBracket| matches!(one.role, BareRole::Open { .. });
        let closes = |one: &BareBracket| one.role == BareRole::Close;
        let before = pieces.start.checked_sub(1).filter(|before| {
            bare(pieces.start)
                .first()
                .is_some_and(|one| one.span.start == from && opens(one))
                && bare(*before)
                    .last()
                    .is_some_and(|one| one.span.end == from && closes(one))
        });
        before.or_else(|| {
            let after = pieces.end;
            (self.tree.tile_at(after).is_some()
                && bare(pieces.end - 1)
                    .last()
                    .is_some_and(|one| one.span.end == to && closes(one))
                && bare(after)
                    .first()
                    .is_some_and(|one| one.span.start == to && opens(one)))
            .then_some(after)
        })
    }

    /// The unresolved references of `pieces`, whose brackets of no
    /// construct pair among them ([`Reader::balanced`]), in source order.
    fn unresolved_of(&self, pieces: Range<usize>) -> Option<Vec<UnresolvedReference>> {
        // A full or a collapsed reference is two pairs of brackets.
        if self.tree.sum_as::<Bares>(pieces.clone()).unresolved < 4 {
            return Some(vec![]);
        }
        let (last, rec) = self.tree.tile_at(pieces.end - 1)?;
        let end = last + rec.tile_bytes;
        let brackets = self.bare_in(pieces)?;
        let (pairs, notes, links) = bare_pairs(&brackets, end);
        let senses = self.senses(&pairs);
        let mut walls = walls_of(&pairs, notes, &links);
        // The pairs of each label, in the order of their `]`: a label is
        // read over its own pairs alone.
        let mut labels: BTreeMap<&str, Vec<usize>> = BTreeMap::new();
        for (index, sense) in senses.iter().enumerate() {
            if let Some(sense) = sense {
                labels.entry(sense.key.as_str()).or_default().push(index);
            }
        }
        let mut out = vec![];
        let mut taken = vec![false; pairs.len()];
        for group in labels.values() {
            // The pairs that the label makes links of, the inner first,
            // by where each starts.
            let mut formed = vec![];
            let mut marked = vec![];
            for index in group {
                let (pair, Some(sense)) = (&pairs[*index], senses[*index].as_ref()) else {
                    continue;
                };
                if taken[*index] || !pair.link || (!pair.embed && walls.block(pair)) {
                    continue;
                }
                // A link holds images: only a link walls off those around.
                if !pair.embed {
                    walls.set(pair.open.start, true);
                    formed.push(pair.open.start);
                }
                if let Some(next) = sense.next {
                    taken[next] = true;
                    marked.push(next);
                    let whole = Bounds::new(pair.open.start, pairs[next].close.end);
                    out.push(UnresolvedReference {
                        whole,
                        label: sense.label,
                        key: sense.key.clone(),
                    });
                }
            }
            for next in marked {
                taken[next] = false;
            }
            for at in formed {
                walls.set(at, false);
            }
        }
        out.sort_by_key(|found| found.whole.start);
        Some(out)
    }

    /// The text of a label, as the parser reads one (`parts::label`,
    /// `label_end::reference`): the bytes of the text of the one inline
    /// host that holds `anchor`, from `from` on, through the pieces that
    /// its text goes on in, with the line endings of its lines and no
    /// container prefix. It ends at `until`, or, with no `until`, at the
    /// first `]` that is not escaped, and is `None` at a `[` that is not
    /// escaped before that, at a blank line, where the text of the host
    /// ends first, or where it is longer than a label can be. The parser
    /// counts a label in two ways, and `skip_indent` tells which: the
    /// label of a full reference or of a definition counts no line ending
    /// and none of the spaces and tabs that start a line after one; the
    /// text of a collapsed or shortcut reference counts every byte. Only
    /// what it counts, and the whitespace that starts its lines, is read:
    /// a few pieces from the one that it starts in (`O(log B)` a piece).
    fn read_label(
        &self,
        anchor: usize,
        from: usize,
        until: Option<usize>,
        skip_indent: bool,
    ) -> Option<String> {
        if until == Some(from) {
            return Some(String::new());
        }
        // A character is at most four bytes.
        let most = 4 * LINK_REFERENCE_SIZE_MAX;
        let (mut piece, mut base, mut rec) = self.tree.tile_at_byte(anchor)?;
        let rel = anchor - base;
        let mut host = rec.hosts.iter().find(|host| {
            host.rel_pieces
                .first()
                .zip(host.rel_pieces.last())
                .is_some_and(|(first, last)| first.start <= rel && rel <= last.end)
        })?;
        let mut out = Vec::new();
        let (mut escaped, mut lead, mut blank, mut before) = (false, false, false, 0u8);
        let mut counted = 0usize;
        // Where the text read so far ends.
        let mut last = from;
        loop {
            for part in &host.rel_pieces {
                let (start, end) = (base + part.start, base + part.end);
                if end <= from {
                    last = last.max(end);
                    continue;
                }
                // The bytes between two texts of the host are the line
                // ending of the one before, where it does not hold it,
                // and the prefix of the next line.
                let start = start.max(from);
                let stop = until.map_or(start, |until| start.min(until));
                let ending = self
                    .text
                    .bytes_on(last, stop.min(last + 2))
                    .take_while(|byte| matches!(byte, b'\n' | b'\r'));
                let end = until.map_or(end, |until| end.min(until));
                for byte in ending.chain(self.text.bytes_on(start, end)) {
                    match byte {
                        b'\n' if before == b'\r' => {}
                        b'\n' | b'\r' if blank => return None,
                        b'\n' | b'\r' => (blank, lead) = (true, true),
                        b' ' | b'\t' if lead && skip_indent => {
                            out.push(byte);
                            before = byte;
                            escaped = false;
                            continue;
                        }
                        b'[' if until.is_none() && !escaped => return None,
                        b']' if until.is_none() && !escaped => {
                            return String::from_utf8(out).ok();
                        }
                        _ => (blank, lead) = (false, false),
                    }
                    if !(skip_indent && matches!(byte, b'\n' | b'\r')) {
                        counted += 1;
                        if counted > most {
                            return None;
                        }
                    }
                    out.push(byte);
                    escaped = !escaped && byte == b'\\';
                    before = byte;
                }
                last = end;
                if until.is_some_and(|until| end >= until) {
                    return String::from_utf8(out).ok();
                }
            }
            // The text of the host goes on in the next piece: the text of
            // a leaf that is open past it, or a line that the end of the
            // piece cuts.
            let piece_end = base + rec.tile_bytes;
            let open = rec.rel_items.iter().any(|item| {
                matches!(
                    item,
                    TileItem::Node(TileNode::Leaf {
                        node,
                        open: true,
                        lines: LeafLines::Text { .. },
                        ..
                    }) if hosted(node, host)
                )
            });
            let cut = last == piece_end;
            if !open && !cut {
                break;
            }
            piece += 1;
            let (next_base, next) = self.tree.tile_at(piece)?;
            let resumed = next.rel_items.iter().find_map(|item| match item {
                TileItem::Node(TileNode::Leaf {
                    node,
                    resumed: true,
                    lines: LeafLines::Text { .. },
                    ..
                }) => Some(node),
                _ => None,
            });
            host = next.hosts.iter().find(|one| match resumed {
                Some(node) if open => hosted(node, one),
                _ => one.rel_pieces.first().is_some_and(|first| first.start == 0),
            })?;
            (base, rec) = (next_base, next);
        }
        // The text of the host ended first: a label that is asked to end
        // past it reads to where it ends.
        until.and_then(|_| String::from_utf8(out).ok())
    }

    /// The text of `label` as the parser reads it ([`Reader::read_label`]).
    fn written(&self, label: Bounds, skip_indent: bool) -> Option<String> {
        self.read_label(label.start, label.start, Some(label.end), skip_indent)
    }

    /// Whether a label that could be that of a definition starts at
    /// `open` (`parts::label`): a `[`, and a `]` after it in the text of
    /// its host ([`Reader::read_label`]).
    fn has_label_at(&self, open: usize) -> bool {
        self.text.bytes_on(open, open + 1).next() == Some(b'[')
            && self
                .read_label(open, open + 1, None, true)
                .is_some_and(|text| definable(&text, true, false))
    }

    /// What each of `pairs` would be, were its label defined: none where
    /// the label could be that of no definition. Each pair is read at most
    /// once in each role that it plays: as the label of the pair before it
    /// and as its own.
    fn senses(&self, pairs: &[BarePair]) -> Vec<Option<Sense>> {
        let mut starts: Vec<usize> = (0..pairs.len()).collect();
        starts.sort_by_key(|index| pairs[*index].open.start);
        let inner = |pair: &BarePair| Bounds::new(pair.open.end, pair.close.start);
        // The key of a pair as the label of a full reference: its text,
        // where that could be the label of a definition (`parts::label`).
        let mut labels: Vec<Option<Option<String>>> = vec![None; pairs.len()];
        let mut label_key = |at: usize| {
            labels[at]
                .get_or_insert_with(|| {
                    self.written(inner(&pairs[at]), true)
                        .filter(|text| definable(text, true, false))
                        .map(|text| normalize_label(&text))
                })
                .clone()
        };
        // The key of a pair as the text of a collapsed or shortcut
        // reference (`label_end::reference`): every byte of it counts, and
        // that of a `[^` that starts no footnote call is looked up as `^`
        // and the rest, which counts with no `^`.
        let mut owns: Vec<Option<Option<String>>> = vec![None; pairs.len()];
        let mut own_key = |at: usize| {
            owns[at]
                .get_or_insert_with(|| {
                    let pair = &pairs[at];
                    let span = Bounds::new(
                        (pair.open.end + usize::from(pair.caret)).min(pair.close.start),
                        pair.close.start,
                    );
                    // The text after a `^` can be blank: the key is `^`.
                    let text = self
                        .written(span, false)
                        .filter(|text| definable(text, false, pair.caret))?;
                    let norm = normalize_label(&text);
                    if !pair.caret {
                        return Some(norm);
                    }
                    // A definition of the key of a `[^` has a label that
                    // does not start with `[^`, which would start a
                    // footnote: a line ending and an indent before the `^`
                    // are none of its size (`parts::label`), and the rest
                    // is the shortest text that normalizes as this one
                    // does: folds can make it shorter than the text.
                    (shortest_label(&norm) < LINK_REFERENCE_SIZE_MAX).then(|| format!("^{norm}"))
                })
                .clone()
        };
        let mut out = Vec::with_capacity(pairs.len());
        for (index, pair) in pairs.iter().enumerate() {
            // The pair right after it, when that is plain: its label, or
            // the text of the pair itself when it is empty.
            let place = starts.partition_point(|other| pairs[*other].open.start < pair.close.end);
            let next = starts
                .get(place)
                .copied()
                .filter(|next| pairs[*next].open.start == pair.close.end && pairs[*next].plain);
            let full = next
                .filter(|next| pairs[*next].open.end < pairs[*next].close.start)
                .and_then(|next| Some((next, label_key(next)?)));
            // A label right after it that is of a construct which formed
            // (a span, a citation, a footnote call) leaves it no reference
            // at all: the parser reads that label, and takes none of
            // these (`label_end::reference_shortcut`).
            if next.is_none() && self.has_label_at(pair.close.end) {
                out.push(None);
                continue;
            }
            // A pair after it whose text is no label leaves it a shortcut
            // one.
            let sense = match full {
                Some((at, key)) => Some(Sense {
                    key,
                    label: inner(&pairs[at]),
                    next,
                }),
                None => own_key(index).map(|key| Sense {
                    key,
                    label: inner(pair),
                    next: next.filter(|next| pairs[*next].open.end == pairs[*next].close.start),
                }),
            };
            out.push(sense);
        }
        out
    }

    /// The token at `offset` of `tile`, preferring the one that starts
    /// there, and the delimiter that it pairs with, as a tile and a token
    /// of that tile: only the piece that holds each is read
    /// (`O(log B + part)`).
    pub(crate) fn partner_at(&self, tile: usize, offset: usize) -> Option<(usize, Token)> {
        let piece = self.pieces_in(tile, Bounds::new(offset, offset))?.start;
        let (_, list) = self.read(piece..piece + 1)?;
        let at = list
            .iter()
            .position(|token| token.bounds.start <= offset && offset < token.bounds.end)
            .or_else(|| list.iter().position(|token| token.bounds.end == offset))?;
        let base = self.token_base(self.pieces(tile)?.start, piece)?;
        let (other, found) = self.partner_of(tile, narrow_wide(base + at))?;
        let (far, slot) = self.token_piece(other, found as usize)?;
        let (_, list) = self.read(far..far + 1)?;
        Some((other, list.get(slot)?.clone()))
    }
}

/// Whether `text` could be the label of a definition (`CommonMark` §4.7),
/// as the parser reads one: not blank, at most [`LINK_REFERENCE_SIZE_MAX`]
/// characters, no blank line, no bracket that is not escaped, and no `\`
/// at its end that would escape its `]`. Where `skip_indent`, a line
/// ending and the spaces and tabs right after it are none of the
/// characters, as `parts::label` counts them; else they are, as the text
/// of a collapsed or shortcut reference counts. Where `allow_blank`, a
/// blank text is one: that after the `^` of a `[^`, whose key is `^`.
pub(crate) fn definable(text: &str, skip_indent: bool, allow_blank: bool) -> bool {
    let (mut escaped, mut count, mut blank) = (false, 0, true);
    // Whether the line so far is blank, after a line ending in the label,
    // whether it is at its start, and the character before.
    let (mut line, mut lead, mut before) = (None, false, '\0');
    for c in text.chars() {
        if !escaped && matches!(c, '[' | ']') {
            return false;
        }
        match c {
            '\n' if before == '\r' => count += usize::from(!skip_indent),
            '\n' | '\r' if line == Some(true) => return false,
            '\n' | '\r' => {
                (line, lead) = (Some(true), true);
                count += usize::from(!skip_indent);
            }
            ' ' | '\t' if lead => count += usize::from(!skip_indent),
            ' ' | '\t' => count += 1,
            _ => {
                (line, lead, blank) = (Some(false), false, false);
                count += 1;
            }
        }
        before = c;
        escaped = !escaped && c == '\\';
        if count > LINK_REFERENCE_SIZE_MAX {
            return false;
        }
    }
    (allow_blank || !blank) && !escaped
}
