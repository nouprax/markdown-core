//! The facts of each part of each tile, kept from one revision to the next
//! by the `EditDiff` of each transaction alone
//! (`docs/architecture/language-server.md` §3.2, §3.3).
//!
//! The parts of a tile are a balanced tree (a treap) that holds, at each
//! node, the bytes and the count of facts of each projection below it. A
//! part stores its length, not its start, so the parts after an edit move by
//! the edit without being visited: an edit costs `O(log P)` for the `P`
//! parts of the tile, plus the parts it reads, and a request that wants the
//! parts at a byte or the parts that hold one projection skips every subtree
//! that has none.

use crate::facts::{derive, Facts};
use markdown_core::ast::Bounds;
use markdown_core::session::{CommittedEdit, EditDiff, OwnerId, ShellField, Snapshot};
use std::collections::{HashMap, HashSet};

/// The facts of one part of a tile.
#[derive(Clone, Debug, PartialEq)]
pub struct Part {
    pub len: usize,
    pub facts: Facts,
}

/// Which document-wide projection a tile has facts for.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum Index {
    Flags,
    Headings,
    Links,
    Labels,
    Definitions,
    Opens,
    Brackets,
}

const INDEXES: [Index; 7] = [
    Index::Flags,
    Index::Headings,
    Index::Links,
    Index::Labels,
    Index::Definitions,
    Index::Opens,
    Index::Brackets,
];

impl Index {
    fn holds(self, facts: &Facts) -> bool {
        match self {
            Self::Flags => !facts.flags.is_empty(),
            Self::Headings => !facts.headings.is_empty(),
            Self::Links => !facts.links.is_empty(),
            Self::Labels => !facts.labels.is_empty(),
            Self::Definitions => !facts.definitions.is_empty(),
            Self::Opens => !facts.opens.is_empty(),
            Self::Brackets => facts.has_unresolved,
        }
    }
}

/// How many parts hold facts of each projection, in the order of
/// [`INDEXES`].
type Counts = [u32; INDEXES.len()];

fn counts_of(facts: &Facts) -> Counts {
    INDEXES.map(|index| u32::from(index.holds(facts)))
}

/// What a request keeps of a subtree, from its start (relative to the
/// tile), its bytes and its counts: a subtree it does not keep is skipped,
/// and so is a part.
pub trait Keep {
    fn keep(&self, start: usize, len: usize, counts: &Counts) -> bool;
}

/// Every part.
pub struct All;

impl Keep for All {
    fn keep(&self, _: usize, _: usize, _: &Counts) -> bool {
        true
    }
}

/// The parts that hold facts of one projection.
pub struct With(pub Index);

impl Keep for With {
    fn keep(&self, _: usize, _: usize, counts: &Counts) -> bool {
        let at = INDEXES
            .iter()
            .position(|index| *index == self.0)
            .expect("an index is listed");
        counts[at] > 0
    }
}

/// The parts that meet `[from, to]`, ends included, relative to the tile.
pub struct Meets(pub usize, pub usize);

impl Keep for Meets {
    fn keep(&self, start: usize, len: usize, _: &Counts) -> bool {
        start <= self.1 && self.0 <= start + len
    }
}

type Tree = Option<Box<Node>>;

#[derive(Debug)]
struct Node {
    part: Part,
    rank: u64,
    left: Tree,
    right: Tree,
    /// Bytes of the subtree.
    bytes: usize,
    /// Counts of the subtree.
    counts: Counts,
    /// Counts of this part alone.
    own: Counts,
}

fn bytes(tree: &Tree) -> usize {
    tree.as_ref().map_or(0, |node| node.bytes)
}

fn counts(tree: &Tree) -> Counts {
    tree.as_ref().map_or([0; INDEXES.len()], |node| node.counts)
}

impl Node {
    fn leaf(part: Part, rank: u64) -> Box<Self> {
        let own = counts_of(&part.facts);
        Box::new(Self {
            bytes: part.len,
            part,
            rank,
            left: None,
            right: None,
            counts: own,
            own,
        })
    }

    fn fix(&mut self) {
        self.bytes = bytes(&self.left) + self.part.len + bytes(&self.right);
        let (left, right) = (counts(&self.left), counts(&self.right));
        for at in 0..INDEXES.len() {
            self.counts[at] = left[at] + self.own[at] + right[at];
        }
    }
}

// `merge` and `split` call themselves once a level of the tree: its height,
// which the random ranks keep at `O(log P)` whatever the text is.

/// The parts of `a` and then those of `b`. `steps` counts the nodes it
/// visits.
fn merge(a: Tree, b: Tree, steps: &mut usize) -> Tree {
    *steps += 1;
    match (a, b) {
        (None, tree) | (tree, None) => tree,
        (Some(mut a), Some(mut b)) => {
            if a.rank > b.rank {
                a.right = merge(a.right.take(), Some(b), steps);
                a.fix();
                Some(a)
            } else {
                b.left = merge(Some(a), b.left.take(), steps);
                b.fix();
                Some(b)
            }
        }
    }
}

/// The parts of `tree` (which starts at `base`) for which `left(start, end)`
/// holds, and the rest; `left` holds for a prefix of the parts. `steps`
/// counts the nodes it visits.
fn split(
    tree: Tree,
    base: usize,
    left: &impl Fn(usize, usize) -> bool,
    steps: &mut usize,
) -> (Tree, Tree) {
    *steps += 1;
    let Some(mut node) = tree else {
        return (None, None);
    };
    let start = base + bytes(&node.left);
    let end = start + node.part.len;
    if left(start, end) {
        let (inner, rest) = split(node.right.take(), end, left, steps);
        node.right = inner;
        node.fix();
        (Some(node), rest)
    } else {
        let (head, inner) = split(node.left.take(), base, left, steps);
        node.left = inner;
        node.fix();
        (head, Some(node))
    }
}

/// The parts of one tile, in source order.
#[derive(Debug, Default)]
pub struct Parts {
    root: Tree,
}

impl Parts {
    /// The parts that `keep` keeps, each with its start relative to the
    /// tile, in source order: `O(log P + k)` for `k` parts kept when `keep`
    /// prunes a range or a projection.
    pub fn each(&self, keep: &impl Keep) -> Vec<(usize, &Part)> {
        let mut out = Vec::new();
        let mut stack: Vec<(&Node, usize)> = Vec::new();
        let mut next = self.root.as_deref().map(|node| (node, 0));
        loop {
            while let Some((node, base)) = next {
                if !keep.keep(base, node.bytes, &node.counts) {
                    break;
                }
                stack.push((node, base));
                next = node.left.as_deref().map(|left| (left, base));
            }
            let Some((node, base)) = stack.pop() else {
                return out;
            };
            let start = base + bytes(&node.left);
            if keep.keep(start, node.part.len, &node.own) {
                out.push((start, &node.part));
            }
            next = node
                .right
                .as_deref()
                .map(|right| (right, start + node.part.len));
        }
    }

    fn holds(&self, index: Index) -> bool {
        With(index).keep(0, 0, &counts(&self.root))
    }
}

/// The parts of every tile of one document, by tile owner.
#[derive(Debug, Default)]
pub struct Ledger {
    tiles: HashMap<OwnerId, Parts>,
    indexes: HashMap<Index, HashSet<OwnerId>>,
    /// The seed of the next rank.
    seed: u64,
    /// Bytes of parts read through the tile readers since the ledger was
    /// made: the work of the server, which the locality gate measures.
    pub read_bytes: usize,
    /// Nodes of the trees of parts that edits visited since the ledger was
    /// made: the rest of that work, which the gate measures too.
    pub steps: usize,
}

const EMPTY: Parts = Parts { root: None };

impl Ledger {
    /// The ledger of every tile of `snapshot`.
    pub fn open(snapshot: &Snapshot) -> Self {
        let mut ledger = Self::default();
        for tile in 0..snapshot.tile_count() {
            let owner = snapshot.tile_owner_at(tile).expect("a tile has an owner");
            let parts = ledger.fill(snapshot, tile, None, None);
            ledger.put(owner, parts);
        }
        ledger
    }

    /// Bring the ledger from the snapshot `diff` starts at to `snapshot`,
    /// where it ends.
    pub fn apply(&mut self, snapshot: &Snapshot, diff: &EditDiff) {
        let mut refreshed = HashSet::with_capacity(diff.tiles.len());
        for delta in &diff.tiles {
            refreshed.insert(delta.owner);
            let Some(after) = delta.after else {
                self.take(delta.owner);
                continue;
            };
            let tile = snapshot
                .tile_index_of(delta.owner)
                .expect("a tile of the diff is in the snapshot");
            let parts = self.take(delta.owner);
            let parts = match delta.before {
                Some(before) if !delta.touched_parts.is_empty() => self.refill_touched(
                    snapshot,
                    tile,
                    before,
                    after,
                    &delta.touched_parts,
                    &diff.text_edits,
                    parts,
                ),
                Some(before) if (before.end - before.start) == (after.end - after.start) => parts,
                _ => self.fill(snapshot, tile, None, None),
            };
            self.put(delta.owner, parts);
        }

        for container in &diff.containers {
            if !container.altered_fields.has(ShellField::Level) {
                continue;
            }
            if let Some(first_tile) = snapshot.tile_at_byte(container.bounds.start) {
                for tile in first_tile..snapshot.tile_count() {
                    let Some(bounds) = snapshot.tile_bounds_at(tile) else {
                        break;
                    };
                    if bounds.start >= container.bounds.end {
                        break;
                    }
                    let owner = snapshot.tile_owner_at(tile).expect("a tile has an owner");
                    if !refreshed.insert(owner) {
                        continue;
                    }
                    let _ = self.take(owner);
                    let parts = self.fill(snapshot, tile, None, None);
                    self.put(owner, parts);
                }
            }
        }
    }

    /// The parts of the tile of `owner` that `keep` keeps.
    pub fn parts(&self, owner: OwnerId, keep: &impl Keep) -> Vec<(usize, &Part)> {
        self.tiles.get(&owner).unwrap_or(&EMPTY).each(keep)
    }

    /// The owners of the tiles that have facts for `index`, in no order.
    pub fn owners(&self, index: Index) -> impl Iterator<Item = OwnerId> + '_ {
        self.indexes.get(&index).into_iter().flatten().copied()
    }

    /// Count of tiles.
    pub fn len(&self) -> usize {
        self.tiles.len()
    }

    /// True for a document with no tiles.
    pub fn is_empty(&self) -> bool {
        self.tiles.is_empty()
    }

    fn take(&mut self, owner: OwnerId) -> Parts {
        for set in self.indexes.values_mut() {
            set.remove(&owner);
        }
        self.tiles.remove(&owner).unwrap_or_default()
    }

    fn put(&mut self, owner: OwnerId, parts: Parts) {
        for index in INDEXES {
            if parts.holds(index) {
                self.indexes.entry(index).or_default().insert(owner);
            }
        }
        self.tiles.insert(owner, parts);
    }

    /// Preserves every kept treap subtree inside `after \ touched_parts` in `O(k log P)`
    /// and reads only the `k` touched gaps.
    #[allow(clippy::too_many_arguments)]
    fn refill_touched(
        &mut self,
        snapshot: &Snapshot,
        tile: usize,
        before: Bounds,
        after: Bounds,
        touched_parts: &[Bounds],
        edits: &[CommittedEdit],
        parts: Parts,
    ) -> Parts {
        let old_len = before.end - before.start;
        let new_len = after.end - after.start;
        let mut rem_old = parts.root;
        let mut old_cur = 0usize;
        let mut kept_runs: Vec<(usize, Tree)> = Vec::with_capacity(touched_parts.len() + 1);

        let mut u_start = after.start;
        for next_end in touched_parts
            .iter()
            .map(|b| (b.start, Some(b.end)))
            .chain(std::iter::once((after.end, None)))
        {
            let (u_end, next_u_start) = next_end;
            if u_start < u_end {
                let old_abs_s = unshift_untouched(edits, u_start);
                let old_rel_s = old_abs_s.saturating_sub(before.start).min(old_len);
                let old_rel_e = (old_rel_s + (u_end - u_start)).min(old_len);
                if old_cur < old_rel_s {
                    let (dropped, rest) = split(
                        rem_old,
                        old_cur,
                        &|start, _| start < old_rel_s,
                        &mut self.steps,
                    );
                    old_cur += bytes(&dropped);
                    rem_old = rest;
                }
                if old_cur < old_rel_e {
                    let (kept, rest) = split(
                        rem_old,
                        old_cur,
                        &|_, end| end <= old_rel_e,
                        &mut self.steps,
                    );
                    if kept.is_some() {
                        let new_rel_s = (u_start - after.start) + (old_cur - old_rel_s);
                        old_cur += bytes(&kept);
                        kept_runs.push((new_rel_s, kept));
                    }
                    rem_old = rest;
                }
            }
            if let Some(ns) = next_u_start {
                u_start = ns;
            }
        }

        let mut acc: Tree = None;
        for (gap_start, right_opt) in kept_runs
            .into_iter()
            .map(|(s, t)| (s, Some(t)))
            .chain(std::iter::once((new_len, None)))
        {
            while bytes(&acc) < gap_start {
                let at = bytes(&acc);
                let (start, part) = self.read(snapshot, tile, after.start, at);
                debug_assert_eq!(start, at, "a part read at a kept border starts there");
                self.seed = self.seed.wrapping_add(0x9E37_79B9_7F4A_7C15);
                acc = merge(
                    acc,
                    Some(Node::leaf(part, mixed(self.seed))),
                    &mut self.steps,
                );
            }
            if let Some(mut right) = right_opt {
                let end = bytes(&acc);
                if end > gap_start {
                    right = split(right, gap_start, &|from, _| from < end, &mut self.steps).1;
                }
                acc = merge(acc, right, &mut self.steps);
            }
        }
        debug_assert_eq!(bytes(&acc), new_len, "the parts partition the tile");
        Parts { root: acc }
    }

    /// The parts of tile `tile`: `left`, which starts the tile, then the
    /// parts read for the gap, then `right`, which ends it. A read that
    /// reaches into `right` drops the parts of it that it covers.
    fn fill(&mut self, snapshot: &Snapshot, tile: usize, mut left: Tree, mut right: Tree) -> Parts {
        let bounds = snapshot.tile_bounds_at(tile).expect("a tile has bounds");
        let len = bounds.end - bounds.start;
        loop {
            let at = bytes(&left);
            let gap = len - bytes(&right);
            if at >= gap {
                debug_assert_eq!(at, gap, "the parts partition the tile");
                return Parts {
                    root: merge(left, right, &mut self.steps),
                };
            }
            let (start, part) = self.read(snapshot, tile, bounds.start, at);
            // The read starts where the parts before it end: what is before
            // `touched` is as it was.
            debug_assert_eq!(start, at, "a part read at a kept border starts there");
            let end = start + part.len;
            if end > gap {
                // A kept part that the read covers is stale.
                right = split(right, gap, &|from, _| from < end, &mut self.steps).1;
            }
            self.seed = self.seed.wrapping_add(0x9E37_79B9_7F4A_7C15);
            left = merge(
                left,
                Some(Node::leaf(part, mixed(self.seed))),
                &mut self.steps,
            );
        }
    }

    /// The part of tile `tile` (which starts at `base`) that holds `at`,
    /// with its start relative to the tile.
    fn read(&mut self, snapshot: &Snapshot, tile: usize, base: usize, at: usize) -> (usize, Part) {
        let point = Bounds::new(base + at, base + at);
        let nodes = snapshot
            .tile_nodes_in(tile, point)
            .expect("a point of a tile is in one of its parts");
        let tokens = snapshot
            .tile_tokens_in(tile, point)
            .expect("a point of a tile is in one of its parts");
        let read = nodes.bounds;
        assert!(
            read.start <= base + at && base + at < read.end,
            "the part that holds a point is around it"
        );
        self.read_bytes += read.end - read.start;
        (
            read.start - base,
            Part {
                len: read.end - read.start,
                facts: derive(&nodes, &tokens),
            },
        )
    }
}

/// A rank from a seed (SplitMix64): ranks that no text can order.
fn mixed(seed: u64) -> u64 {
    let mut z = seed;
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

fn unshift_untouched(edits: &[CommittedEdit], new_pos: usize) -> usize {
    let mut old_total: usize = 0;
    let mut new_total: usize = 0;
    for edit in edits {
        if edit.new_range.end <= new_pos {
            old_total += edit.old_range.end - edit.old_range.start;
            new_total += edit.new_range.end - edit.new_range.start;
        } else {
            break;
        }
    }
    new_pos.saturating_sub(new_total) + old_total
}
