//! Persistent 3-level B-tree sum-tree (`BlockTree`) of owner-relative syntax subtrees.
//!
//! Separates immutable syntax content (`Arc<BlockRecord>`, `Arc<InlineData>`,
//! `Arc<Vec<Node>>` with tile-relative `Bounds`) from absolute document byte offsets,
//! so inserting or deleting bytes at the top of a 100,000-block document shifts
//! all trailing block positions in `O(1)` without rewriting a single trailing node.

use crate::ast::{Bounds, Kind, Node};
use crate::event::Event;
use crate::session::index::{DefKey, DefRecord, OrderKey};
use crate::session::{HostId, OwnerId, ProfileId};
use std::sync::Arc;

const BLOCK_FANOUT: usize = 64;

/// Checkpoint state verified before splicing untouched suffix tiles.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct CheckpointState {
    pub profile_id: ProfileId,
    pub at_doc_start: bool,
}

/// Cross-blank-line interaction class of a closed top-level tile.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CombineKind {
    /// Ordinary closed block (Paragraph, ATX/Setext Heading, Fenced Code, `HtmlBlock`, Comment, etc.).
    Plain,
    /// List with its marker byte (`*`, `+`, `-`, `.`, `)`) and `anchor.is_none()` status.
    List { marker: u8, unanchored: bool },
    /// `DefinitionList` (can absorb adjacent `Term\n: Body` across blank lines).
    DefList,
    /// Unanchored Callout or Table (can absorb standalone `#id#` line after blank line).
    Anchorable,
}

/// Cached, position-independent inline parse artifact of one [`InlineHostSlot`].
#[derive(Clone, Debug)]
pub struct InlineData {
    /// Resolved inline events with tile-relative `point.index` coordinates.
    pub(crate) sub_events: Vec<Event>,
    /// Custom inline tokens `(rel_start, rel_end, literal, as_code)` emitted inside this host.
    pub(crate) custom_tokens: Vec<(usize, usize, String, bool)>,
    /// All normalized `DefKey`s probed (both hits and misses) while resolving this host.
    pub probed_defs: Vec<DefKey>,
}

/// Descriptor and cached result of one inline region (`Text` or `Cell`) inside a [`BlockRecord`].
#[derive(Clone, Debug)]
pub struct InlineHostSlot {
    pub host_id: HostId,
    pub head_event_idx: usize,
    pub in_table_cell: bool,
    /// Physical source segments relative to the owning tile's start byte.
    pub rel_pieces: Vec<Bounds>,
    pub data: Arc<InlineData>,
}

/// Immutable, tile-relative top-level syntax unit stored in [`BlockTree`].
#[derive(Clone, Debug)]
pub struct BlockRecord {
    pub owner_id: OwnerId,
    pub order_key: OrderKey,
    /// Total byte width of this tile (`[tile_start, tile_end)`), including trailing blank lines.
    pub tile_bytes: usize,
    /// Furthest lookahead byte offset past `tile_bytes` inspected when parsing this tile.
    pub read_ahead_bytes: usize,
    pub entry_state: CheckpointState,
    pub combine_kind: CombineKind,
    /// True if `span.end` depends on `blank_tail` (`ThematicBreak`, `Footnote`, `CodeIndented`, `List`).
    pub uses_blank_tail: bool,
    /// True if this tile ends at document EOF and relied on EOF line-ending trimming.
    pub built_at_eof: bool,
    pub defs: Vec<DefRecord>,
    /// Unexpanded block-level event stream (tile-relative byte indices) shared across remote inline updates.
    pub(crate) block_events: Arc<Vec<Event>>,
    pub hosts: Vec<InlineHostSlot>,
    /// Optional `Metadata` node (tile-relative `Bounds`) when this tile begins with frontmatter.
    pub rel_metadata: Option<Arc<Node>>,
    /// Compiled top-level content AST nodes with tile-relative `Bounds`.
    pub rel_nodes: Arc<Vec<Node>>,
}

impl BlockRecord {
    pub fn stats(&self) -> BlockStats {
        let max_reach = if self.read_ahead_bytes > 0 {
            self.tile_bytes + self.read_ahead_bytes
        } else {
            0
        };
        BlockStats {
            bytes: self.tile_bytes,
            tiles: 1,
            ast_blocks: self.rel_nodes.len(),
            max_reach,
        }
    }
}

/// Associative summary over a sequence of [`BlockRecord`]s.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct BlockStats {
    pub bytes: usize,
    pub tiles: usize,
    pub ast_blocks: usize,
    /// Furthest byte offset (relative to subtree start) reached by any tile with `read_ahead_bytes > 0`,
    /// or `0` if every tile in this subtree has `read_ahead_bytes == 0`.
    pub max_reach: usize,
}

impl BlockStats {
    #[must_use]
    pub fn combine(self, right: Self) -> Self {
        let right_reach = if right.max_reach > 0 {
            self.bytes + right.max_reach
        } else {
            0
        };
        Self {
            bytes: self.bytes + right.bytes,
            tiles: self.tiles + right.tiles,
            ast_blocks: self.ast_blocks + right.ast_blocks,
            max_reach: self.max_reach.max(right_reach),
        }
    }
}

#[derive(Clone, Debug)]
pub(crate) struct BlockLeaf {
    stats: BlockStats,
    items: Vec<Arc<BlockRecord>>,
}

impl BlockLeaf {
    fn new(items: Vec<Arc<BlockRecord>>) -> Arc<Self> {
        let mut stats = BlockStats::default();
        for item in &items {
            stats = stats.combine(item.stats());
        }
        Arc::new(Self { stats, items })
    }

    pub(crate) fn bytes(&self) -> usize {
        self.stats.bytes
    }
}

#[derive(Clone, Debug)]
pub(crate) struct BlockNode1 {
    stats: BlockStats,
    items: Vec<Arc<BlockLeaf>>,
}

impl BlockNode1 {
    fn new(items: Vec<Arc<BlockLeaf>>) -> Arc<Self> {
        let mut stats = BlockStats::default();
        for item in &items {
            stats = stats.combine(item.stats);
        }
        Arc::new(Self { stats, items })
    }

    pub(crate) fn bytes(&self) -> usize {
        self.stats.bytes
    }
}

#[derive(Clone, Debug)]
struct BlockNode2 {
    stats: BlockStats,
    items: Vec<Arc<BlockNode1>>,
}

impl BlockNode2 {
    fn new(items: Vec<Arc<BlockNode1>>) -> Arc<Self> {
        let mut stats = BlockStats::default();
        for item in &items {
            stats = stats.combine(item.stats);
        }
        Arc::new(Self { stats, items })
    }
}

/// Persistent 3-level B-tree sum-tree over [`BlockRecord`]s with zero recursive types.
#[derive(Clone, Debug, Default)]
pub struct BlockTree {
    stats: BlockStats,
    roots: Vec<Arc<BlockNode2>>,
}

impl BlockTree {
    pub fn from_records(records: &[Arc<BlockRecord>]) -> Self {
        if records.is_empty() {
            return Self::default();
        }
        let mut leaves = Vec::with_capacity(records.len().div_ceil(BLOCK_FANOUT));
        for chunk in records.chunks(BLOCK_FANOUT) {
            leaves.push(BlockLeaf::new(chunk.to_vec()));
        }
        let mut n1_list = Vec::with_capacity(leaves.len().div_ceil(BLOCK_FANOUT));
        for chunk in leaves.chunks(BLOCK_FANOUT) {
            n1_list.push(BlockNode1::new(chunk.to_vec()));
        }
        let mut roots = Vec::with_capacity(n1_list.len().div_ceil(BLOCK_FANOUT));
        for chunk in n1_list.chunks(BLOCK_FANOUT) {
            roots.push(BlockNode2::new(chunk.to_vec()));
        }
        Self::from_roots(roots)
    }

    fn from_roots(roots: Vec<Arc<BlockNode2>>) -> Self {
        let mut stats = BlockStats::default();
        for r in &roots {
            stats = stats.combine(r.stats);
        }
        Self { stats, roots }
    }

    pub fn tile_count(&self) -> usize {
        self.stats.tiles
    }

    pub fn ast_block_count(&self) -> usize {
        self.stats.ast_blocks
    }

    pub fn total_bytes(&self) -> usize {
        self.stats.bytes
    }

    /// Look up tile `tile_idx` and its absolute start byte in `O(log B)`.
    pub fn tile_at(&self, tile_idx: usize) -> Option<(usize, &Arc<BlockRecord>)> {
        if tile_idx >= self.stats.tiles {
            return None;
        }
        let mut rem = tile_idx;
        let mut byte_off = 0usize;
        for n2 in &self.roots {
            if rem >= n2.stats.tiles {
                rem -= n2.stats.tiles;
                byte_off += n2.stats.bytes;
                continue;
            }
            for n1 in &n2.items {
                if rem >= n1.stats.tiles {
                    rem -= n1.stats.tiles;
                    byte_off += n1.stats.bytes;
                    continue;
                }
                for leaf in &n1.items {
                    if rem >= leaf.stats.tiles {
                        rem -= leaf.stats.tiles;
                        byte_off += leaf.stats.bytes;
                        continue;
                    }
                    for rec in &leaf.items {
                        if rem == 0 {
                            return Some((byte_off, rec));
                        }
                        rem -= 1;
                        byte_off += rec.tile_bytes;
                    }
                }
            }
        }
        None
    }

    /// Find the tile at `byte_offset` in `O(log B)`, returning `(tile_idx, tile_start, rec)`.
    pub fn tile_at_byte(&self, byte_offset: usize) -> Option<(usize, usize, &Arc<BlockRecord>)> {
        if self.stats.tiles == 0 {
            return None;
        }
        let clamped = byte_offset.min(self.stats.bytes);
        let mut tile_idx = 0usize;
        let mut byte_pos = 0usize;
        for n2 in &self.roots {
            if byte_pos + n2.stats.bytes < clamped
                || (byte_pos + n2.stats.bytes == clamped
                    && tile_idx + n2.stats.tiles < self.stats.tiles)
            {
                byte_pos += n2.stats.bytes;
                tile_idx += n2.stats.tiles;
                continue;
            }
            for n1 in &n2.items {
                if byte_pos + n1.stats.bytes < clamped
                    || (byte_pos + n1.stats.bytes == clamped
                        && tile_idx + n1.stats.tiles < self.stats.tiles)
                {
                    byte_pos += n1.stats.bytes;
                    tile_idx += n1.stats.tiles;
                    continue;
                }
                for leaf in &n1.items {
                    if byte_pos + leaf.stats.bytes < clamped
                        || (byte_pos + leaf.stats.bytes == clamped
                            && tile_idx + leaf.stats.tiles < self.stats.tiles)
                    {
                        byte_pos += leaf.stats.bytes;
                        tile_idx += leaf.stats.tiles;
                        continue;
                    }
                    for rec in &leaf.items {
                        let rec_end = byte_pos + rec.tile_bytes;
                        if clamped < rec_end || tile_idx + 1 == self.stats.tiles {
                            return Some((tile_idx, byte_pos, rec));
                        }
                        byte_pos = rec_end;
                        tile_idx += 1;
                    }
                }
            }
        }
        None
    }

    /// Find the earliest tile in `0..limit_tile` whose `read_ahead_bytes > 0` reaches `>= mark_offset`,
    /// pruning entire subtrees whose `max_reach` falls short in `O(log B)`. Returns `(tile_idx, visited_steps)`.
    pub fn first_reach_tile(
        &self,
        limit_tile: usize,
        mark_offset: usize,
    ) -> (Option<usize>, usize) {
        let cap = limit_tile.min(self.stats.tiles);
        if cap == 0 || self.stats.max_reach == 0 || self.stats.max_reach < mark_offset {
            return (None, 1);
        }
        let mut steps = 0usize;
        let mut tile_idx = 0usize;
        let mut byte_pos = 0usize;
        for n2 in &self.roots {
            steps += 1;
            if tile_idx >= cap {
                break;
            }
            if n2.stats.max_reach == 0 || byte_pos + n2.stats.max_reach < mark_offset {
                tile_idx += n2.stats.tiles;
                byte_pos += n2.stats.bytes;
                continue;
            }
            for n1 in &n2.items {
                steps += 1;
                if tile_idx >= cap {
                    break;
                }
                if n1.stats.max_reach == 0 || byte_pos + n1.stats.max_reach < mark_offset {
                    tile_idx += n1.stats.tiles;
                    byte_pos += n1.stats.bytes;
                    continue;
                }
                for leaf in &n1.items {
                    steps += 1;
                    if tile_idx >= cap {
                        break;
                    }
                    if leaf.stats.max_reach == 0 || byte_pos + leaf.stats.max_reach < mark_offset {
                        tile_idx += leaf.stats.tiles;
                        byte_pos += leaf.stats.bytes;
                        continue;
                    }
                    for rec in &leaf.items {
                        steps += 1;
                        if tile_idx >= cap {
                            break;
                        }
                        if rec.read_ahead_bytes > 0
                            && byte_pos + rec.tile_bytes + rec.read_ahead_bytes >= mark_offset
                        {
                            return (Some(tile_idx), steps);
                        }
                        tile_idx += 1;
                        byte_pos += rec.tile_bytes;
                    }
                }
            }
        }
        (None, steps)
    }

    /// Look up the `ast_idx`-th top-level content AST block in `O(log B)`, returning
    /// `(tile_start_byte, record, local_node_idx)`.
    pub fn ast_block_at(&self, ast_idx: usize) -> Option<(usize, &Arc<BlockRecord>, usize)> {
        if ast_idx >= self.stats.ast_blocks {
            return None;
        }
        let mut rem = ast_idx;
        let mut byte_off = 0usize;
        for n2 in &self.roots {
            if rem >= n2.stats.ast_blocks {
                rem -= n2.stats.ast_blocks;
                byte_off += n2.stats.bytes;
                continue;
            }
            for n1 in &n2.items {
                if rem >= n1.stats.ast_blocks {
                    rem -= n1.stats.ast_blocks;
                    byte_off += n1.stats.bytes;
                    continue;
                }
                for leaf in &n1.items {
                    if rem >= leaf.stats.ast_blocks {
                        rem -= leaf.stats.ast_blocks;
                        byte_off += leaf.stats.bytes;
                        continue;
                    }
                    for rec in &leaf.items {
                        if rem < rec.rel_nodes.len() {
                            return Some((byte_off, rec, rem));
                        }
                        rem -= rec.rel_nodes.len();
                        byte_off += rec.tile_bytes;
                    }
                }
            }
        }
        None
    }

    /// Replace a single tile at `tile_idx` in `O(log B)`, sharing all sibling subtrees.
    #[must_use]
    pub fn replace_tile(&self, tile_idx: usize, replacement: &Arc<BlockRecord>) -> Self {
        let mut rem = tile_idx;
        let mut new_roots = Vec::with_capacity(self.roots.len());
        for n2 in &self.roots {
            if rem >= n2.stats.tiles {
                rem -= n2.stats.tiles;
                new_roots.push(Arc::clone(n2));
                continue;
            }
            let mut rem1 = rem;
            let mut new_n1 = Vec::with_capacity(n2.items.len());
            for n1 in &n2.items {
                if rem1 >= n1.stats.tiles {
                    rem1 -= n1.stats.tiles;
                    new_n1.push(Arc::clone(n1));
                    continue;
                }
                let mut rem0 = rem1;
                let mut new_leaves = Vec::with_capacity(n1.items.len());
                for leaf in &n1.items {
                    if rem0 >= leaf.stats.tiles {
                        rem0 -= leaf.stats.tiles;
                        new_leaves.push(Arc::clone(leaf));
                        continue;
                    }
                    let mut items = leaf.items.clone();
                    items[rem0] = Arc::clone(replacement);
                    new_leaves.push(BlockLeaf::new(items));
                    rem0 = usize::MAX / 2;
                }
                new_n1.push(BlockNode1::new(new_leaves));
                rem1 = usize::MAX / 2;
            }
            new_roots.push(BlockNode2::new(new_n1));
            rem = usize::MAX / 2;
        }
        Self::from_roots(new_roots)
    }

    /// Collect untouched tile sub-range `[start_tile, end_tile)` into `out_n1` in `O(log B)`
    /// without visiting individual `BlockRecord`s inside interior subtrees!
    pub(crate) fn collect_tile_range(
        &self,
        start_tile: usize,
        end_tile: usize,
        out_n1: &mut Vec<Arc<BlockPiece>>,
    ) {
        if start_tile >= end_tile || start_tile >= self.stats.tiles {
            return;
        }
        let limit = end_tile.min(self.stats.tiles);
        let mut cur = 0usize;
        for n2 in &self.roots {
            let n2_end = cur + n2.stats.tiles;
            if n2_end <= start_tile {
                cur = n2_end;
                continue;
            }
            if cur >= limit {
                break;
            }
            for n1 in &n2.items {
                let n1_end = cur + n1.stats.tiles;
                if n1_end <= start_tile {
                    cur = n1_end;
                    continue;
                }
                if cur >= limit {
                    break;
                }
                if cur >= start_tile && n1_end <= limit {
                    out_n1.push(Arc::new(BlockPiece::Node1(Arc::clone(n1))));
                    cur = n1_end;
                    continue;
                }
                for leaf in &n1.items {
                    let l_end = cur + leaf.stats.tiles;
                    if l_end <= start_tile {
                        cur = l_end;
                        continue;
                    }
                    if cur >= limit {
                        break;
                    }
                    if cur >= start_tile && l_end <= limit {
                        out_n1.push(Arc::new(BlockPiece::Leaf(Arc::clone(leaf))));
                    } else {
                        let from = start_tile.saturating_sub(cur);
                        let to = (limit - cur).min(leaf.items.len());
                        out_n1.push(Arc::new(BlockPiece::Records(leaf.items[from..to].to_vec())));
                    }
                    cur = l_end;
                }
            }
        }
    }

    /// Rebuild a balanced `BlockTree` from spliced pieces in `O(pieces)`.
    pub(crate) fn assemble(pieces: Vec<Arc<BlockPiece>>) -> Self {
        let mut n1_out: Vec<Arc<BlockNode1>> = Vec::new();
        let mut leaf_held: Vec<Arc<BlockLeaf>> = Vec::new();
        let mut rec_held: Vec<Arc<BlockRecord>> = Vec::new();

        let flush_recs = |rec_held: &mut Vec<Arc<BlockRecord>>,
                          leaf_held: &mut Vec<Arc<BlockLeaf>>| {
            if rec_held.is_empty() {
                return;
            }
            let recs = core::mem::take(rec_held);
            for chunk in recs.chunks(BLOCK_FANOUT) {
                leaf_held.push(BlockLeaf::new(chunk.to_vec()));
            }
        };
        let flush_leaves = |leaf_held: &mut Vec<Arc<BlockLeaf>>,
                            n1_out: &mut Vec<Arc<BlockNode1>>| {
            if leaf_held.is_empty() {
                return;
            }
            let leaves = core::mem::take(leaf_held);
            for chunk in leaves.chunks(BLOCK_FANOUT) {
                n1_out.push(BlockNode1::new(chunk.to_vec()));
            }
        };

        for piece in pieces {
            match piece.as_ref() {
                BlockPiece::Node1(n1) => {
                    flush_recs(&mut rec_held, &mut leaf_held);
                    if n1.items.len() >= BLOCK_FANOUT / 4 && leaf_held.is_empty() {
                        n1_out.push(Arc::clone(n1));
                    } else {
                        leaf_held.extend(n1.items.iter().cloned());
                        while leaf_held.len() >= BLOCK_FANOUT {
                            let rest = leaf_held.split_off(BLOCK_FANOUT);
                            n1_out.push(BlockNode1::new(leaf_held));
                            leaf_held = rest;
                        }
                    }
                }
                BlockPiece::Leaf(leaf) => {
                    if leaf.items.len() >= BLOCK_FANOUT / 4 && rec_held.is_empty() {
                        leaf_held.push(Arc::clone(leaf));
                        if leaf_held.len() >= BLOCK_FANOUT {
                            let rest = leaf_held.split_off(BLOCK_FANOUT);
                            n1_out.push(BlockNode1::new(leaf_held));
                            leaf_held = rest;
                        }
                    } else {
                        rec_held.extend(leaf.items.iter().cloned());
                        while rec_held.len() >= BLOCK_FANOUT {
                            let rest = rec_held.split_off(BLOCK_FANOUT);
                            leaf_held.push(BlockLeaf::new(rec_held));
                            rec_held = rest;
                        }
                    }
                }
                BlockPiece::Records(recs) => {
                    rec_held.extend(recs.iter().cloned());
                    while rec_held.len() >= BLOCK_FANOUT {
                        let rest = rec_held.split_off(BLOCK_FANOUT);
                        leaf_held.push(BlockLeaf::new(rec_held));
                        rec_held = rest;
                    }
                }
            }
        }
        flush_recs(&mut rec_held, &mut leaf_held);
        flush_leaves(&mut leaf_held, &mut n1_out);

        let mut roots = Vec::with_capacity(n1_out.len().div_ceil(BLOCK_FANOUT));
        for chunk in n1_out.chunks(BLOCK_FANOUT) {
            roots.push(BlockNode2::new(chunk.to_vec()));
        }
        Self::from_roots(roots)
    }

    /// Iterate all `(tile_start_byte, &Arc<BlockRecord>)` pairs in document order.
    pub fn iter_tiles(&self) -> Vec<(usize, &Arc<BlockRecord>)> {
        let mut out = Vec::with_capacity(self.stats.tiles);
        let mut pos = 0usize;
        for n2 in &self.roots {
            for n1 in &n2.items {
                for leaf in &n1.items {
                    for rec in &leaf.items {
                        out.push((pos, rec));
                        pos += rec.tile_bytes;
                    }
                }
            }
        }
        out
    }

    /// Explicitly materialize the full canonical [`Node`] AST (`O(n)` iterative walk, zero recursion).
    pub fn materialize_ast(&self, doc_span_end: usize) -> (Node, usize) {
        let mut content = Vec::with_capacity(self.stats.ast_blocks);
        let mut metadata: Option<Box<Node>> = None;
        let mut node_count = 1usize;
        let mut byte_pos = 0usize;

        for n2 in &self.roots {
            for n1 in &n2.items {
                for leaf in &n1.items {
                    for rec in &leaf.items {
                        if byte_pos == 0 {
                            if let Some(meta) = &rec.rel_metadata {
                                let (shifted, count) = clone_shifted(meta, 0);
                                node_count += count;
                                metadata = Some(Box::new(shifted));
                            }
                        }
                        for rel in rec.rel_nodes.iter() {
                            let (shifted, count) = clone_shifted(rel, byte_pos);
                            node_count += count;
                            content.push(shifted);
                        }
                        byte_pos += rec.tile_bytes;
                    }
                }
            }
        }

        let doc = Node::new(
            Kind::Document { metadata, content },
            Bounds::new(0, doc_span_end),
        );
        (doc, node_count)
    }
}

/// Spliceable subtree unit used by [`BlockTree::collect_tile_range`] and [`BlockTree::assemble`].
#[derive(Clone, Debug)]
pub(crate) enum BlockPiece {
    Node1(Arc<BlockNode1>),
    Leaf(Arc<BlockLeaf>),
    Records(Vec<Arc<BlockRecord>>),
}

/// Clone `root` while adding `offset` to every `Node.span` using an explicit post-order
/// heap stack so recursive `<Node as Clone>::clone` is never instantiated in LLVM IR.
#[allow(clippy::too_many_lines)]
pub fn clone_shifted(root: &Node, offset: usize) -> (Node, usize) {
    use crate::ast::{Note, Referent};

    enum Task<'a> {
        Enter(&'a Node),
        Assemble(&'a Node, usize),
    }

    let mut tasks = vec![Task::Enter(root)];
    let mut built: Vec<Node> = Vec::new();
    let mut count = 0usize;

    while let Some(task) = tasks.pop() {
        match task {
            Task::Enter(node) => {
                let children = node.owned();
                tasks.push(Task::Assemble(node, children.len()));
                for child in children.into_iter().rev() {
                    tasks.push(Task::Enter(child));
                }
            }
            Task::Assemble(node, owned_len) => {
                count += 1;
                let span = Bounds::new(node.span.start + offset, node.span.end + offset);
                let split_at = built.len() - owned_len;
                let mut iter = built.split_off(split_at).into_iter();
                let take_n = |it: &mut std::vec::IntoIter<Node>, n: usize| -> Vec<Node> {
                    it.by_ref().take(n).collect()
                };

                let kind = match &node.kind {
                    Kind::Document { metadata, content } => {
                        let m = metadata
                            .as_ref()
                            .map(|_| Box::new(iter.next().expect("metadata child")));
                        let c = take_n(&mut iter, content.len());
                        Kind::Document {
                            metadata: m,
                            content: c,
                        }
                    }
                    Kind::Callout {
                        variant,
                        collapsed,
                        title,
                        content,
                    } => {
                        let t = title.as_ref().map(|items| take_n(&mut iter, items.len()));
                        let c = take_n(&mut iter, content.len());
                        Kind::Callout {
                            variant: variant.clone(),
                            collapsed: *collapsed,
                            title: t,
                            content: c,
                        }
                    }
                    Kind::Paragraph { content } => Kind::Paragraph {
                        content: take_n(&mut iter, content.len()),
                    },
                    Kind::Heading { level, content } => Kind::Heading {
                        level: *level,
                        content: take_n(&mut iter, content.len()),
                    },
                    Kind::ThematicBreak => Kind::ThematicBreak,
                    Kind::List {
                        flavor,
                        start,
                        delimiter,
                        tight,
                        items,
                    } => Kind::List {
                        flavor: *flavor,
                        start: *start,
                        delimiter: *delimiter,
                        tight: *tight,
                        items: take_n(&mut iter, items.len()),
                    },
                    Kind::ListItem { status, content } => Kind::ListItem {
                        status: *status,
                        content: take_n(&mut iter, content.len()),
                    },
                    Kind::CodeBlock {
                        info,
                        language,
                        literal,
                        fenced,
                        closed,
                    } => Kind::CodeBlock {
                        info: info.clone(),
                        language: language.clone(),
                        literal: literal.clone(),
                        fenced: *fenced,
                        closed: *closed,
                    },
                    Kind::HtmlBlock { literal } => Kind::HtmlBlock {
                        literal: literal.clone(),
                    },
                    Kind::FormulaBlock { literal } => Kind::FormulaBlock {
                        literal: literal.clone(),
                    },
                    Kind::Table {
                        columns,
                        head,
                        content,
                    } => {
                        let h = take_n(&mut iter, head.len());
                        let c = take_n(&mut iter, content.len());
                        Kind::Table {
                            columns: columns.clone(),
                            head: h,
                            content: c,
                        }
                    }
                    Kind::DirectiveBlock {
                        name,
                        label,
                        content,
                    } => {
                        let l = label
                            .as_ref()
                            .map(|_| Box::new(iter.next().expect("label child")));
                        let c = take_n(&mut iter, content.len());
                        Kind::DirectiveBlock {
                            name: name.clone(),
                            label: l,
                            content: c,
                        }
                    }
                    Kind::Text { literal } => Kind::Text {
                        literal: literal.clone(),
                    },
                    Kind::SoftBreak => Kind::SoftBreak,
                    Kind::LineBreak => Kind::LineBreak,
                    Kind::Code { literal } => Kind::Code {
                        literal: literal.clone(),
                    },
                    Kind::Html { literal } => Kind::Html {
                        literal: literal.clone(),
                    },
                    Kind::Formula { mode, literal } => Kind::Formula {
                        mode: *mode,
                        literal: literal.clone(),
                    },
                    Kind::Emphasis { content } => Kind::Emphasis {
                        content: take_n(&mut iter, content.len()),
                    },
                    Kind::Strong { content } => Kind::Strong {
                        content: take_n(&mut iter, content.len()),
                    },
                    Kind::Strikethrough { content } => Kind::Strikethrough {
                        content: take_n(&mut iter, content.len()),
                    },
                    Kind::Link {
                        dest,
                        title,
                        content,
                    } => Kind::Link {
                        dest: dest.clone(),
                        title: title.clone(),
                        content: take_n(&mut iter, content.len()),
                    },
                    Kind::Embed {
                        dest,
                        title,
                        dimensions,
                        content,
                    } => Kind::Embed {
                        dest: dest.clone(),
                        title: title.clone(),
                        dimensions: *dimensions,
                        content: take_n(&mut iter, content.len()),
                    },
                    Kind::Directive { name, label } => Kind::Directive {
                        name: name.clone(),
                        label: label
                            .as_ref()
                            .map(|_| Box::new(iter.next().expect("label child"))),
                    },
                    Kind::Cite { citations } => Kind::Cite {
                        citations: take_n(&mut iter, citations.len()),
                    },
                    Kind::TableRow { cells } => Kind::TableRow {
                        cells: take_n(&mut iter, cells.len()),
                    },
                    Kind::TableCell { content } => Kind::TableCell {
                        content: take_n(&mut iter, content.len()),
                    },
                    Kind::DirectiveLabel { content } => Kind::DirectiveLabel {
                        content: take_n(&mut iter, content.len()),
                    },
                    Kind::Comment { literal } => Kind::Comment {
                        literal: literal.clone(),
                    },
                    Kind::CrossLink { dest, label } => Kind::CrossLink {
                        dest: dest.clone(),
                        label: label.clone(),
                    },
                    Kind::Mark { content } => Kind::Mark {
                        content: take_n(&mut iter, content.len()),
                    },
                    Kind::CrossEmbed {
                        dest,
                        label,
                        dimensions,
                    } => Kind::CrossEmbed {
                        dest: dest.clone(),
                        label: label.clone(),
                        dimensions: *dimensions,
                    },
                    Kind::Insertion { content } => Kind::Insertion {
                        content: take_n(&mut iter, content.len()),
                    },
                    Kind::Span { content } => Kind::Span {
                        content: take_n(&mut iter, content.len()),
                    },
                    Kind::Superscript { content } => Kind::Superscript {
                        content: take_n(&mut iter, content.len()),
                    },
                    Kind::Subscript { content } => Kind::Subscript {
                        content: take_n(&mut iter, content.len()),
                    },
                    Kind::DefinitionList { definitions } => Kind::DefinitionList {
                        definitions: take_n(&mut iter, definitions.len()),
                    },
                    Kind::Definition {
                        term,
                        bodies,
                        compact,
                    } => {
                        let t = take_n(&mut iter, term.len());
                        let mut b_out = Vec::with_capacity(bodies.len());
                        for body in bodies {
                            b_out.push(take_n(&mut iter, body.len()));
                        }
                        Kind::Definition {
                            term: t,
                            bodies: b_out,
                            compact: *compact,
                        }
                    }
                    Kind::Citation {
                        referent,
                        prefix,
                        suffix,
                    } => {
                        let r = match referent {
                            Referent::Bib { key, mode } => Referent::Bib {
                                key: key.clone(),
                                mode: *mode,
                            },
                            Referent::Footnote(Note::Label(lbl)) => {
                                Referent::Footnote(Note::Label(lbl.clone()))
                            }
                            Referent::Footnote(Note::Inline(_)) => Referent::Footnote(
                                Note::Inline(Box::new(iter.next().expect("inline note child"))),
                            ),
                        };
                        let p = take_n(&mut iter, prefix.len());
                        let s = take_n(&mut iter, suffix.len());
                        Kind::Citation {
                            referent: r,
                            prefix: p,
                            suffix: s,
                        }
                    }
                    Kind::Footnote { label, content } => Kind::Footnote {
                        label: label.clone(),
                        content: take_n(&mut iter, content.len()),
                    },
                    Kind::Metadata { fields } => Kind::Metadata {
                        fields: fields.clone(),
                    },
                    Kind::Reference { label, dest, title } => Kind::Reference {
                        label: label.clone(),
                        dest: dest.clone(),
                        title: title.clone(),
                    },
                    Kind::Topic { name } => Kind::Topic { name: name.clone() },
                };

                built.push(Node {
                    span,
                    anchor: node.anchor.clone(),
                    attributes: node.attributes.clone(),
                    kind,
                });
            }
        }
    }

    (built.pop().expect("expected root node"), count)
}
