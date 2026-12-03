//! The changed tiles of a transaction: what an [`EditDiff`][] lists.
//!
//! The driver tells which tiles it read again, removed or made, and which
//! have a host that a definition elsewhere reached. Each of those is listed
//! with the causes that hold for it, found from what the tile read as before
//! and what it reads as now, so a tile that came out as it was is not listed.
//! A tile whose bytes and record are as they were can still read otherwise:
//! through a container it is in, whose fields the tile that opens or ends
//! the container, or one in it, decides, and through the identifier line
//! after a block. Those are found from the tiles that did change.
//!
//! This is of the session root: it reads two snapshots, and the driver does
//! not reach it.
//!
//! [`EditDiff`]: crate::session::EditDiff

use crate::ast::{Bounds, Kind, Node};
use crate::session::driver::Effects;
use crate::session::index::DefKey;
use crate::session::read::{TileNodes, Token};
use crate::session::tree::{TileItem, TileNode};
use crate::session::{Cause, Causes, CommittedEdit, OwnerId, Snapshot, TileDelta};
use std::collections::{BTreeMap, BTreeSet};

/// What a tile reads as, with offsets from its start.
struct Look {
    nodes: TileNodes,
    tokens: Vec<Token>,
}

fn local(bounds: Bounds, base: usize) -> Bounds {
    Bounds::new(bounds.start - base, bounds.end - base)
}

fn look(snapshot: &Snapshot, tile: usize) -> Option<Look> {
    let mut nodes = snapshot.tile_nodes(tile)?;
    let mut tokens = snapshot.tile_tokens(tile)?;
    let base = nodes.bounds.start;
    nodes.bounds = local(nodes.bounds, base);
    for head in &mut nodes.path {
        if let Some(opener) = &mut head.opener {
            opener.bounds = local(opener.bounds, base);
        }
    }
    // The nodes are laid flat, each with a bare node where it owned one:
    // two flat lists are the same where the trees were, and are told
    // apart one level deep, whatever the depth of the trees.
    let mut left: Vec<Node> = core::mem::take(&mut nodes.nodes);
    left.reverse();
    while let Some(mut node) = left.pop() {
        node.span = local(node.span, base);
        let mut owned = vec![];
        for child in node.owned_mut() {
            let shell = Node::new(Kind::ThematicBreak, Bounds::new(0, 0));
            owned.push(core::mem::replace(child, shell));
        }
        left.extend(owned.into_iter().rev());
        nodes.nodes.push(node);
    }
    if let Some(piece) = &mut nodes.piece {
        piece.bounds = local(piece.bounds, base);
    }
    for token in &mut tokens {
        token.bounds = local(token.bounds, base);
    }
    Some(Look { nodes, tokens })
}

/// The causes that tell `old` from `new`, but for the text.
fn told(old: &Look, new: &Look) -> Causes {
    let (left, right) = (&old.nodes, &new.nodes);
    let shape = left.path.len() == right.path.len()
        && left
            .path
            .iter()
            .zip(&right.path)
            .all(|(one, other)| one.outer == other.outer && one.opener == other.opener);
    let mut causes = Causes::default();
    if !shape
        || left.bounds != right.bounds
        || left.nodes != right.nodes
        || left.roots != right.roots
        || left.piece != right.piece
        || old.tokens != new.tokens
    {
        causes = causes.with(Cause::Structure);
    }
    if shape
        && left.path.iter().zip(&right.path).any(|(one, other)| {
            one.props != other.props
                || one.anchor != other.anchor
                || one.attributes != other.attributes
        })
    {
        causes = causes.with(Cause::Container);
    }
    causes
}

fn meets(one: Bounds, other: Bounds) -> bool {
    one.start < other.end && other.start < one.end
}

/// Whether an edit changed bytes of a tile that was at `old` and is at `new`.
fn touched(edits: &[CommittedEdit], old: Option<Bounds>, new: Option<Bounds>) -> bool {
    edits.iter().any(|edit| {
        old.is_some_and(|bounds| meets(edit.old_range, bounds))
            || new.is_some_and(|bounds| meets(edit.new_range, bounds))
    })
}

/// Where the old offset `at`, which is at the start of a tile, is now.
fn mapped(edits: &[CommittedEdit], at: usize) -> usize {
    let mut out = at;
    for edit in edits {
        if edit.old_range.end <= at {
            out = edit.new_range.end + (at - edit.old_range.end);
        } else if edit.old_range.start < at {
            out = edit.new_range.end;
        }
    }
    out
}

/// The definitions that the hosts of `tile` probed.
fn probes(snapshot: &Snapshot, tile: usize, into: &mut BTreeSet<DefKey>) {
    if let Some((_, rec)) = snapshot.state.tree.tile_at(tile) {
        for host in &rec.hosts {
            into.extend(host.data.probed_defs.iter().cloned());
        }
    }
}

/// Whether the tile has an identifier line, which gives its identifier to
/// what is before it.
fn names(snapshot: &Snapshot, tile: usize) -> bool {
    snapshot.state.tree.tile_at(tile).is_some_and(|(_, rec)| {
        rec.rel_items
            .iter()
            .any(|item| matches!(item, TileItem::Node(TileNode::AnchorLine { .. })))
    })
}

/// Whether the tile at `tile` is in the container at `bounds`.
fn holds(snapshot: &Snapshot, tile: usize, bounds: Bounds) -> bool {
    let mut depth = 0u16;
    while let Some(found) = snapshot.container_bounds(tile, depth) {
        if found == bounds {
            return true;
        }
        depth += 1;
    }
    false
}

struct Finder<'a> {
    old: &'a Snapshot,
    new: &'a Snapshot,
    edits: &'a [CommittedEdit],
    /// The tiles that were looked at, by where they were and are.
    was: BTreeSet<usize>,
    now: BTreeSet<usize>,
    /// The tiles that the driver told of, by where they were and are.
    told_was: BTreeSet<usize>,
    told_now: BTreeSet<usize>,
    /// The tiles on both sides that read otherwise, by where they are.
    other_now: BTreeSet<usize>,
    /// The containers whose tiles were each looked at.
    held: BTreeSet<(bool, usize, usize)>,
    out: BTreeMap<(usize, bool, usize), TileDelta>,
}

impl Finder<'_> {
    /// Whether a definition that the tile probed, before or now, is another.
    fn referred(&self, was: usize, now: usize) -> bool {
        let mut list = BTreeSet::new();
        probes(self.old, was, &mut list);
        probes(self.new, now, &mut list);
        list.iter().any(|each| {
            self.old.state.relations.winner(each) != self.new.state.relations.winner(each)
        })
    }

    fn list(&mut self, delta: TileDelta) {
        if delta.causes.is_vacant() {
            return;
        }
        let at = match (delta.new, delta.old) {
            (Some(new), _) => new.start,
            (None, Some(old)) => mapped(self.edits, old.start),
            (None, None) => return,
        };
        self.out.insert(
            (
                at,
                delta.new.is_some(),
                delta.old.map_or(0, |old| old.start),
            ),
            delta,
        );
    }

    /// A tile that is on one side alone.
    fn lone(&mut self, owner: OwnerId, old: Option<Bounds>, new: Option<Bounds>) {
        let was = old.and_then(|_| self.old.tile_index_of(owner));
        let now = new.and_then(|_| self.new.tile_index_of(owner));
        self.was.extend(was);
        self.now.extend(now);
        let mut causes = Causes::default().with(Cause::Structure);
        if touched(self.edits, old, new) {
            causes = causes.with(Cause::Text);
        }
        // No definition is another for a host that was not, or is no more.
        self.list(TileDelta {
            owner,
            old,
            new,
            causes,
        });
    }

    /// A tile that is on both sides: at `was` before, and at `now`.
    fn pair(&mut self, was: usize, now: usize) {
        let fresh = self.now.insert(now);
        self.was.insert(was);
        if !fresh {
            return;
        }
        let (Some(old), Some(new)) = (look(self.old, was), look(self.new, now)) else {
            return;
        };
        let (Some(from), Some(to), Some(owner)) = (
            self.old.tile_bounds_at(was),
            self.new.tile_bounds_at(now),
            self.new.tile_owner_at(now),
        ) else {
            return;
        };
        let mut causes = told(&old, &new);
        if touched(self.edits, Some(from), Some(to)) {
            causes = causes.with(Cause::Text);
        }
        if self.referred(was, now) {
            causes = causes.with(Cause::Reference);
        }
        if !causes.is_vacant() {
            self.other_now.insert(now);
        }
        self.list(TileDelta {
            owner,
            old: Some(from),
            new: Some(to),
            causes,
        });
    }

    /// Whether the tile at `tile` of a side is in `first..=last`, was not
    /// told of, and reads otherwise on the other side.
    fn tells(&mut self, fresh: bool, tile: Option<usize>, first: usize, last: usize) -> bool {
        let Some(tile) = tile.filter(|tile| (first..=last).contains(tile)) else {
            return false;
        };
        let told = if fresh {
            &self.told_now
        } else {
            &self.told_was
        };
        if told.contains(&tile) {
            return false;
        }
        let Some((was, now)) = self.other(fresh, tile) else {
            return false;
        };
        self.pair(was, now);
        self.other_now.contains(&now)
    }

    /// The tile at `tile` of `side` on the other side, when it is on both.
    fn other(&self, fresh: bool, tile: usize) -> Option<(usize, usize)> {
        let (here, there) = if fresh {
            (self.new, self.old)
        } else {
            (self.old, self.new)
        };
        let far = there.tile_index_of(here.tile_owner_at(tile)?)?;
        Some(if fresh { (far, tile) } else { (tile, far) })
    }

    /// The tiles that read otherwise through the tile at `tile`, which
    /// changed: those of each container it is in, when a tile next to it
    /// tells that the container is another, and an identifier line after
    /// it. What a tile reads of a container is of the whole container, of
    /// the share of it before the tile, or of the fence at its other end:
    /// so of a run of changed tiles the tile before it and the tile after
    /// it tell of each tile between the fences, and the tiles of the
    /// fences tell of each other.
    fn reach(&mut self, fresh: bool, tile: usize) {
        let here = if fresh { self.new } else { self.old };
        let mut depth = 0u16;
        while let Some(bounds) = here.container_bounds(tile, depth) {
            depth += 1;
            if bounds.end <= bounds.start || self.held.contains(&(fresh, bounds.start, bounds.end))
            {
                continue;
            }
            let (Some(first), Some(mut last)) = (
                here.tile_at_byte(bounds.start),
                here.tile_at_byte(bounds.end - 1),
            ) else {
                continue;
            };
            let close = last;
            // The blank lines after a container, and the identifier line
            // that names it, are in it too.
            while holds(here, last + 1, bounds) {
                last += 1;
            }
            let near = [
                tile.checked_sub(1),
                Some(tile + 1),
                Some(first),
                Some(close),
            ];
            if !near
                .into_iter()
                .any(|each| self.tells(fresh, each, first, last))
            {
                continue;
            }
            self.held.insert((fresh, bounds.start, bounds.end));
            for each in first..=last {
                if let Some((was, now)) = self.other(fresh, each) {
                    self.pair(was, now);
                }
            }
        }
        if names(here, tile + 1) {
            if let Some((was, now)) = self.other(fresh, tile + 1) {
                self.pair(was, now);
            }
        }
    }
}

/// The changed tiles of the transaction from `old` to `new`, of which the
/// driver tells `effects`, in the order of where each is, then was.
pub(crate) fn tiles(old: &Snapshot, new: &Snapshot, effects: &Effects) -> Vec<TileDelta> {
    let mut finder = Finder {
        old,
        new,
        edits: &effects.text_edits,
        was: BTreeSet::new(),
        now: BTreeSet::new(),
        told_was: BTreeSet::new(),
        told_now: BTreeSet::new(),
        other_now: BTreeSet::new(),
        held: BTreeSet::new(),
        out: BTreeMap::new(),
    };
    for (owner, bounds) in &effects.removed {
        finder.lone(*owner, Some(*bounds), None);
    }
    for (owner, bounds) in &effects.inserted {
        finder.lone(*owner, None, Some(*bounds));
    }
    for owner in effects
        .replaced
        .iter()
        .map(|(owner, _, _)| owner)
        .chain(effects.remote.iter().map(|(owner, _)| owner))
    {
        if let (Some(was), Some(now)) = (old.tile_index_of(*owner), new.tile_index_of(*owner)) {
            finder.pair(was, now);
        }
    }
    // A whole new document has no tile that is as it was.
    if old.profile().id() == new.profile().id() {
        let was: Vec<usize> = finder.was.iter().copied().collect();
        let now: Vec<usize> = finder.now.iter().copied().collect();
        finder.told_was = was.iter().copied().collect();
        finder.told_now = now.iter().copied().collect();
        for tile in was {
            finder.reach(false, tile);
        }
        for tile in now {
            finder.reach(true, tile);
        }
    }
    finder.out.into_values().collect()
}
