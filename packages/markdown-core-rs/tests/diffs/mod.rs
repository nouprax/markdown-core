//! The check of an `EditDiff` beside the two snapshots it is between
//! (`docs/architecture/editor-integration.md` A2.1).

use markdown_core::ast::{Bounds, Kind, Node};
use markdown_core::session::{Class, EditDiff, Snapshot, TokenOwner};

/// Where a container head starts, when it does in the tile: the span of
/// its opener, and how much nodes are of its head.
type Place = Option<(Bounds, u32)>;

/// What a container head shows a tile inside it.
type Head = (
    Kind,
    Option<String>,
    markdown_core::ast::Attributes,
    u32,
    Option<u32>,
    bool,
);

/// What a tile reads as, with offsets from its start.
#[derive(Debug, PartialEq)]
struct Look {
    size: usize,
    shape: Vec<Place>,
    heads: Vec<Head>,
    nodes: Vec<Node>,
    piece: Option<(Bounds, String)>,
    tokens: Vec<(Bounds, Class, TokenOwner)>,
    labels: Vec<String>,
    /// Whether the tile is cut in more than one part.
    cut: bool,
}

/// Where the heads of `look` start, as two tiles that are both cut are
/// told apart by: the head row of a table that is cut in parts is the
/// opener of the table to the end of the row, but no part of it reads
/// where the row ends (`docs/architecture/language-server.md` G7).
fn shape_of(look: &Look, cut: bool) -> Vec<Place> {
    look.shape
        .iter()
        .zip(&look.heads)
        .map(|(place, head)| {
            place.map(|(bounds, nodes)| {
                let row = cut && nodes == 1 && matches!(head.0, Kind::Table { .. });
                (
                    if row {
                        Bounds::new(bounds.start, bounds.start)
                    } else {
                        bounds
                    },
                    nodes,
                )
            })
        })
        .collect()
}

fn local(bounds: Bounds, base: usize) -> Bounds {
    Bounds::new(bounds.start - base, bounds.end - base)
}

fn look(snapshot: &Snapshot, tile: usize) -> Look {
    let bounds = snapshot.tile_bounds_at(tile).expect("expected a tile");
    look_in(snapshot, tile, bounds)
}

/// What the part of `tile` that holds `bounds` reads as, with offsets from
/// the start of the part.
fn look_in(snapshot: &Snapshot, tile: usize, bounds: Bounds) -> Look {
    let nodes = snapshot
        .tile_nodes_in(tile, bounds)
        .expect("expected a part");
    let tokens = snapshot
        .tile_tokens_in(tile, bounds)
        .expect("expected a part");
    let base = nodes.bounds.start;
    let mut labels = vec![];
    let mut list = nodes.nodes;
    let mut left: Vec<&mut Node> = list.iter_mut().collect();
    while let Some(node) = left.pop() {
        node.span = local(node.span, base);
        match &node.kind {
            Kind::Link {
                dest: markdown_core::ast::Destination::Reference(label),
                ..
            }
            | Kind::Embed {
                dest: markdown_core::ast::Destination::Reference(label),
                ..
            } => labels.push(label.clone()),
            _ => {}
        }
        left.extend(node.owned_mut());
    }
    Look {
        size: nodes.bounds.end - base,
        shape: nodes
            .path
            .iter()
            .map(|head| {
                head.opener
                    .map(|opener| (local(opener.bounds, base), opener.head_nodes))
            })
            .collect(),
        heads: nodes
            .path
            .iter()
            .map(|head| {
                (
                    head.shell.kind.clone(),
                    head.shell.anchor.clone(),
                    head.shell.attributes.clone(),
                    head.slot,
                    head.offset,
                    head.closed,
                )
            })
            .collect(),
        nodes: list,
        piece: nodes
            .piece
            .map(|piece| (local(piece.bounds, base), piece.literal)),
        tokens: tokens
            .iter()
            .map(|token| (local(token.bounds, base), token.class, token.owner))
            .collect(),
        labels,
        cut: snapshot
            .tile_nodes_in(tile, Bounds::new(bounds.start, bounds.start))
            .is_some_and(|first| first.bounds.end < bounds.end),
    }
}

/// The tokens of `tile` as far as they are in `part`, from `base`: what
/// each is, but for where its partner is and what holds it.
fn clip(snapshot: &Snapshot, tile: usize, part: Bounds, base: usize) -> Vec<(Bounds, String)> {
    snapshot
        .tile_tokens(tile)
        .expect("expected a tile")
        .iter()
        .filter_map(|token| {
            let start = token.bounds.start.max(part.start);
            let end = token.bounds.end.min(part.end);
            let class = match token.class {
                Class::Delimiter(mark) => format!("{:?} {:?}", mark.role, mark.state),
                other => format!("{other:?}"),
            };
            (start < end).then(|| (Bounds::new(start - base, end - base), class))
        })
        .collect()
}

/// The part of a listed tile that reads otherwise is in the tile, is read
/// alone as it is, and what is before it and after it in the tile is as it
/// was.
fn check_part(
    source: &str,
    (old, was): (&Snapshot, Option<usize>),
    (new, now): (&Snapshot, Option<usize>),
    tile: &markdown_core::session::TileDelta,
) {
    let Some(after) = tile.after else {
        assert_eq!(tile.touched, None, "a part of no tile in {source:?}");
        return;
    };
    let now = now.expect("expected a tile");
    let part = tile.touched.expect("expected a part");
    assert!(
        after.start <= part.start && part.end <= after.end && part.start < part.end,
        "{tile:?} in {source:?}"
    );
    assert_eq!(
        new.tile_nodes_in(now, part).map(|nodes| nodes.bounds),
        Some(part),
        "{tile:?} is read alone in {source:?}"
    );
    let (Some(before), Some(was)) = (tile.before, was) else {
        assert_eq!(part, after, "a tile that came, in {source:?}");
        return;
    };
    let (lead, tail) = (part.start - after.start, after.end - part.end);
    if part == after {
        return;
    }
    assert!(
        lead + tail <= before.end - before.start,
        "{tile:?} has more that is as it was than it was, in {source:?}"
    );
    let first = (
        Bounds::new(before.start, before.start + lead),
        Bounds::new(after.start, part.start),
    );
    let last = (
        Bounds::new(before.end - tail, before.end),
        Bounds::new(part.end, after.end),
    );
    for (one, two) in [first, last] {
        // Each part of the tile there reads as it did, moved: a host that
        // keeps what it read of a part reads none of them again.
        let mut at = two.start;
        while at < two.end {
            let now_part = look_in(new, now, Bounds::new(at, at));
            let back = one.start + (at - two.start);
            assert_eq!(
                look_in(old, was, Bounds::new(back, back)),
                now_part,
                "{tile:?}: the part at {at} outside its part reads otherwise in {source:?}"
            );
            at += now_part.size;
        }
        assert_eq!(
            clip(old, was, one, one.start),
            clip(new, now, two, two.start),
            "{tile:?} outside its part in {source:?}"
        );
        assert_eq!(
            &old.text()[one.start..one.end],
            &new.text()[two.start..two.end],
            "{tile:?} outside its part in {source:?}"
        );
    }
}

fn meets(one: Bounds, other: Bounds) -> bool {
    one.start < other.end && other.start < one.end
}

/// A2.1: `diff` lists each tile of `new` that is not what it was in `old`,
/// with each cause that holds for it and no other, and lists no tile that
/// is what it was.
pub fn check_diff(source: &str, old: &Snapshot, new: &Snapshot, diff: &EditDiff) {
    use markdown_core::session::Cause;
    let touched = |was: Option<Bounds>, now: Option<Bounds>| {
        diff.text_edits.iter().any(|edit| {
            was.is_some_and(|bounds| meets(edit.old_range, bounds))
                || now.is_some_and(|bounds| meets(edit.new_range, bounds))
        })
    };
    let other = |label: &String| {
        let value = |snapshot: &Snapshot| {
            snapshot
                .resolve_reference(label)
                .map(|found| (found.destination, found.title))
        };
        value(old) != value(new)
    };
    let mut listed = std::collections::BTreeMap::new();
    let mut last = None;
    for tile in &diff.tiles {
        assert!(
            listed.insert(tile.owner, *tile).is_none(),
            "a tile is listed twice in {source:?}: {diff:?}"
        );
        assert!(!tile.causes.is_vacant(), "a tile with no cause: {tile:?}");
        if let Some(now) = tile.after {
            assert!(
                last.is_none_or(|before| before <= now.start),
                "tiles out of order in {source:?}: {diff:?}"
            );
            last = Some(now.start);
        }
    }
    let mut left_over = vec![];
    let mut come = vec![];
    for (owner, tile) in &listed {
        let was = old.tile_index_of(*owner);
        let now = new.tile_index_of(*owner);
        check_part(source, (old, was), (new, now), tile);
        assert_eq!(
            tile.before,
            was.and_then(|at| old.tile_bounds_at(at)),
            "where {tile:?} was, in {source:?}"
        );
        assert_eq!(
            tile.after,
            now.and_then(|at| new.tile_bounds_at(at)),
            "where {tile:?} is, in {source:?}"
        );
        match (was, now) {
            (Some(at), None) => left_over.push((tile, look(old, at))),
            (None, Some(at)) => come.push((tile, look(new, at))),
            (Some(_), Some(_)) => {}
            (None, None) => panic!("{tile:?} is in neither snapshot of {source:?}"),
        }
    }
    for owner in old.block_owners() {
        assert!(
            new.tile_index_of(owner).is_some() || listed.contains_key(&owner),
            "a removed tile is not listed in {source:?}: {diff:?}"
        );
    }
    for (index, owner) in new.block_owners().into_iter().enumerate() {
        let now = new.tile_bounds_at(index);
        let after = look(new, index);
        let (was, expected) = match old.tile_index_of(owner) {
            Some(at) => {
                let before = look(old, at);
                let mut expected = vec![];
                let cut = before.cut && after.cut;
                let shape = shape_of(&before, cut) == shape_of(&after, cut);
                if !shape
                    || before.size != after.size
                    || before.nodes != after.nodes
                    || before.piece != after.piece
                    || before.tokens != after.tokens
                {
                    expected.push(Cause::Structure);
                }
                if shape && before.heads != after.heads {
                    expected.push(Cause::Container);
                }
                let labels: Vec<&String> = before.labels.iter().chain(&after.labels).collect();
                (
                    old.tile_bounds_at(at),
                    (expected, labels.into_iter().any(other)),
                )
            }
            // No definition is another for a host that was not.
            None => (None, (vec![Cause::Structure], false)),
        };
        let (mut causes, refers) = expected;
        if touched(was, now) {
            causes.push(Cause::Text);
        }
        let found = listed.get(&owner);
        if causes.is_empty() && !refers {
            // What a host asked for and made no link of (`[a][b]` asks for
            // `a`, a footnote label is asked for as one) lists no tile.
            assert!(
                found.is_none(),
                "tile {index} is as it was, and listed as {found:?}, in {source:?}"
            );
            continue;
        }
        let found = found.unwrap_or_else(|| {
            let before = old.tile_index_of(owner).map(|at| look(old, at).heads);
            panic!(
                "tile {index} at {now:?} changed ({causes:?}, {refers}) and is not listed: was in {before:?}, is in {:?}, of {source:?}: {:?}",
                after.heads, diff.tiles
            )
        });
        for cause in [Cause::Text, Cause::Structure, Cause::Container] {
            assert_eq!(
                found.causes.has(cause),
                causes.contains(&cause),
                "{cause:?} of tile {index} ({found:?}) in {source:?}"
            );
        }
        // A definition that came or went, or is another, shows here in a
        // link or an image that names it, before or now, and in no other
        // tile.
        assert_eq!(
            found.causes.has(Cause::Reference),
            refers,
            "Reference of tile {index} ({found:?}) in {source:?}"
        );
    }
    // A tile that is read again as it was keeps its owner. Another profile
    // reads the whole document again: each tile goes, and each comes.
    if old.profile().id() != new.profile().id() {
        return;
    }
    // "As it was" is: no edit meets it, it stands where the edits before
    // it moved it, and it reads the same.
    let moved = |was: Bounds| {
        let before = || {
            diff.text_edits
                .iter()
                .filter(|edit| edit.old_range.end <= was.start)
        };
        let came: usize = before()
            .map(|edit| edit.new_range.end - edit.new_range.start)
            .sum();
        let went: usize = before()
            .map(|edit| edit.old_range.end - edit.old_range.start)
            .sum();
        Some(was.start + came - went)
    };
    for (left, before) in &left_over {
        for (right, after) in &come {
            let same_place = !touched(left.before, right.after)
                && left.before.and_then(moved) == right.after.map(|now| now.start);
            assert!(
                !same_place || before != after,
                "{left:?} went and {right:?} came, and are one tile, in {source:?}"
            );
        }
    }
}
