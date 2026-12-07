//! The facts of each part of each tile, kept from one revision to the next
//! by the `EditDiff` of each transaction alone
//! (`docs/architecture/language-server.md` §3.2, §3.3).

use crate::facts::{derive, Facts};
use markdown_core::ast::Bounds;
use markdown_core::session::{EditDiff, OwnerId, Snapshot};
use std::collections::{HashMap, HashSet};

/// The facts of one part of a tile.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Part {
    /// Where the part starts, relative to its tile.
    pub start: usize,
    pub len: usize,
    pub facts: Facts,
}

impl Part {
    pub fn end(&self) -> usize {
        self.start + self.len
    }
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
}

const INDEXES: [Index; 6] = [
    Index::Flags,
    Index::Headings,
    Index::Links,
    Index::Labels,
    Index::Definitions,
    Index::Opens,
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
        }
    }
}

/// The parts of every tile of one document, by tile owner.
#[derive(Debug, Default)]
pub struct Ledger {
    tiles: HashMap<OwnerId, Vec<Part>>,
    indexes: HashMap<Index, HashSet<OwnerId>>,
    /// Bytes of parts read through the tile readers since the ledger was
    /// made: the work of the server, which the locality gate measures.
    pub read_bytes: usize,
}

impl Ledger {
    /// The ledger of every tile of `snapshot`.
    pub fn open(snapshot: &Snapshot) -> Self {
        let mut ledger = Self::default();
        for tile in 0..snapshot.tile_count() {
            let owner = snapshot.tile_owner_at(tile).expect("a tile has an owner");
            let mut parts = Vec::new();
            ledger.fill(snapshot, tile, &mut parts);
            ledger.put(owner, parts);
        }
        ledger
    }

    /// Bring the ledger from the snapshot `diff` starts at to `snapshot`,
    /// where it ends.
    pub fn apply(&mut self, snapshot: &Snapshot, diff: &EditDiff) {
        for delta in &diff.tiles {
            let Some(after) = delta.after else {
                self.take(delta.owner);
                continue;
            };
            let tile = snapshot
                .tile_index_of(delta.owner)
                .expect("a tile of the diff is in the snapshot");
            let mut parts = self.take(delta.owner);
            match (delta.before, delta.touched) {
                (Some(before), Some(touched)) => {
                    let head = touched.start - after.start;
                    let tail = after.end - touched.end;
                    let old_tail = (before.end - before.start) - tail;
                    let shift = |start: usize| {
                        start + (after.end - after.start) - (before.end - before.start)
                    };
                    parts = parts
                        .into_iter()
                        .filter_map(|mut part| {
                            if part.end() <= head {
                                Some(part)
                            } else if part.start >= old_tail {
                                part.start = shift(part.start);
                                Some(part)
                            } else {
                                None
                            }
                        })
                        .collect();
                }
                _ => parts.clear(),
            }
            self.fill(snapshot, tile, &mut parts);
            self.put(delta.owner, parts);
        }
    }

    /// The parts of the tile of `owner`, in source order.
    pub fn parts(&self, owner: OwnerId) -> &[Part] {
        self.tiles.get(&owner).map_or(&[], Vec::as_slice)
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

    fn take(&mut self, owner: OwnerId) -> Vec<Part> {
        for set in self.indexes.values_mut() {
            set.remove(&owner);
        }
        self.tiles.remove(&owner).unwrap_or_default()
    }

    fn put(&mut self, owner: OwnerId, parts: Vec<Part>) {
        for index in INDEXES {
            if parts.iter().any(|part| index.holds(&part.facts)) {
                self.indexes.entry(index).or_default().insert(owner);
            }
        }
        self.tiles.insert(owner, parts);
    }

    /// Read the parts of tile `tile` that `parts` (sorted, relative to the
    /// tile) do not cover, so that they partition the tile.
    fn fill(&mut self, snapshot: &Snapshot, tile: usize, parts: &mut Vec<Part>) {
        let bounds = snapshot.tile_bounds_at(tile).expect("a tile has bounds");
        let len = bounds.end - bounds.start;
        let mut kept = std::mem::take(parts).into_iter().peekable();
        let mut at = 0;
        while at < len {
            if let Some(part) = kept.next_if(|part| part.start == at) {
                at = part.end();
                parts.push(part);
                continue;
            }
            let part = self.read(snapshot, tile, bounds.start, at);
            // The read starts where the parts before it end: what is before
            // `touched` is as it was.
            debug_assert_eq!(part.start, at, "a part read at a kept border starts there");
            while parts.last().is_some_and(|last| last.end() > part.start) {
                parts.pop();
            }
            at = part.end();
            // A kept part that the read covers is stale.
            while kept.next_if(|old| old.start < at).is_some() {}
            parts.push(part);
        }
    }

    /// The part of tile `tile` (which starts at `base`) that holds `at`,
    /// relative to the tile.
    fn read(&mut self, snapshot: &Snapshot, tile: usize, base: usize, at: usize) -> Part {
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
        Part {
            start: read.start - base,
            len: read.end - read.start,
            facts: derive(snapshot, &nodes, &tokens),
        }
    }
}
