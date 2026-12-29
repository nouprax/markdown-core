//! The check of an `EditDiff` beside the two snapshots it is between
//! (`docs/architecture/editor-integration.md` A2.1-Tile & A2.1-Container).

use markdown_core::ast::{Bounds, Flow, Kind, Node};
use markdown_core::session::{
    Cause, Class, CommittedEdit, EditDiff, NodeHead, OwnerId, ShellField, ShellFields, Snapshot,
    TokenOwner,
};
use std::collections::{BTreeMap, BTreeSet};

/// Where a container head starts, when it does in the tile: the span of
/// its opener, and how much nodes are of its head.
type Place = Option<(Bounds, u32)>;

fn canonical_shell_form(head: &NodeHead) -> (Kind, u32) {
    let mut kind = head.shell.kind.clone();
    match &mut kind {
        Kind::Callout {
            variant, collapsed, ..
        } => {
            *variant = None;
            *collapsed = None;
        }
        Kind::CodeBlock {
            info,
            language,
            closed,
            ..
        } => {
            *info = None;
            *language = None;
            *closed = false;
        }
        Kind::List { tight, .. } => {
            *tight = false;
        }
        Kind::Definition { compact, .. } => {
            *compact = false;
        }
        Kind::Heading { level, .. } => {
            *level = 0;
        }
        Kind::Table { columns, .. } => {
            columns.clear();
        }
        _ => {}
    }
    (kind, head.slot)
}

fn test_diff_shell_fields(old: &NodeHead, new: &NodeHead, same_table_cols: bool) -> ShellFields {
    assert_eq!(
        canonical_shell_form(old),
        canonical_shell_form(new),
        "surviving non-Structure tile changed container shell form or slot: {old:?} vs {new:?}"
    );
    let mut out = ShellFields::NONE;
    if old.shell.anchor != new.shell.anchor {
        out = out.with(ShellField::Anchor);
    }
    if old.shell.attributes != new.shell.attributes {
        out = out.with(ShellField::Attributes);
    }
    if old.closed != new.closed {
        out = out.with(ShellField::Closed);
    }
    if !same_table_cols {
        out = out.with(ShellField::Columns);
    }
    match (&old.shell.kind, &new.shell.kind) {
        (
            Kind::Callout {
                variant: v1,
                collapsed: c1,
                ..
            },
            Kind::Callout {
                variant: v2,
                collapsed: c2,
                ..
            },
        ) if v1 != v2 || c1 != c2 => {
            out = out.with(ShellField::Callout);
        }
        (
            Kind::CodeBlock {
                info: i1,
                language: l1,
                closed: cl1,
                ..
            },
            Kind::CodeBlock {
                info: i2,
                language: l2,
                closed: cl2,
                ..
            },
        ) => {
            if i1 != i2 || l1 != l2 {
                out = out.with(ShellField::CodeInfo);
            }
            if cl1 != cl2 {
                out = out.with(ShellField::Closed);
            }
        }
        (Kind::List { tight: t1, .. }, Kind::List { tight: t2, .. }) if t1 != t2 => {
            out = out.with(ShellField::Tight);
        }
        (Kind::Definition { compact: c1, .. }, Kind::Definition { compact: c2, .. })
            if c1 != c2 =>
        {
            out = out.with(ShellField::Tight);
        }
        (Kind::Heading { level: l1, .. }, Kind::Heading { level: l2, .. }) if l1 != l2 => {
            out = out.with(ShellField::Level);
        }
        (Kind::Table { columns: c1, .. }, Kind::Table { columns: c2, .. }) if c1 != c2 => {
            out = out.with(ShellField::Columns);
        }
        _ => {}
    }
    out
}

#[derive(Debug)]
struct ShellWrap(NodeHead);

impl PartialEq for ShellWrap {
    fn eq(&self, other: &Self) -> bool {
        canonical_shell_form(&self.0) == canonical_shell_form(&other.0)
    }
}

/// What a container head shows a tile inside it.
type Head = (
    Kind,
    Option<String>,
    markdown_core::ast::Attributes,
    u32,
    bool,
);

/// Part-local or tile-own reading, with offsets from the start of the read.
#[derive(Debug, PartialEq)]
struct Look {
    size: usize,
    shape: Vec<(Place, Option<ShellWrap>)>,
    cut_heads: Vec<Head>,
    nodes: Vec<Node>,
    piece: Option<(Bounds, String)>,
    tokens: Vec<(Bounds, Class, TokenOwner)>,
    labels: Vec<String>,
}

fn local(bounds: Bounds, base: usize) -> Bounds {
    Bounds::new(bounds.start - base, bounds.end - base)
}

fn look(snapshot: &Snapshot, tile: usize) -> Look {
    let nodes = snapshot.tile_nodes(tile).expect("expected a tile");
    let tokens = snapshot.tile_tokens(tile).expect("expected a tile");
    let whole_depth = nodes.path.len();
    look_from(nodes, &tokens, whole_depth, true)
}

/// What the part of `tile` that holds `bounds` reads as, with offsets from
/// the start of the part, excluding inherited tile-enclosing `path[..whole_depth]`
/// shells (which are checked by `A2.1-Container`) while retaining part-local
/// `shape` and cut-leaf `path[whole_depth..]` heads.
fn look_in(snapshot: &Snapshot, tile: usize, bounds: Bounds, whole_depth: usize) -> Look {
    let nodes = snapshot
        .tile_nodes_in(tile, bounds)
        .expect("expected a part");
    let tokens = snapshot
        .tile_tokens_in(tile, bounds)
        .expect("expected a part");
    look_from(nodes, &tokens, whole_depth, false)
}

fn look_from(
    nodes: markdown_core::session::TileNodes,
    tokens: &[markdown_core::session::Token],
    whole_depth: usize,
    with_shells: bool,
) -> Look {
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
            .enumerate()
            .map(|(d, head)| {
                (
                    head.opener
                        .map(|opener| (local(opener.bounds, base), opener.head_nodes)),
                    (with_shells && d < whole_depth).then(|| ShellWrap(head.clone())),
                )
            })
            .collect(),
        cut_heads: nodes
            .path
            .iter()
            .skip(whole_depth.min(nodes.path.len()))
            .map(|head| {
                (
                    head.shell.kind.clone(),
                    head.shell.anchor.clone(),
                    head.shell.attributes.clone(),
                    head.slot,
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

fn meets(one: Bounds, other: Bounds) -> bool {
    one.start < other.end && other.start < one.end
}

fn old_offset_before_edits(new_offset: usize, text_edits: &[CommittedEdit]) -> usize {
    let before = || {
        text_edits
            .iter()
            .filter(|edit| edit.new_range.end <= new_offset)
    };
    let came: usize = before()
        .map(|edit| edit.new_range.end - edit.new_range.start)
        .sum();
    let went: usize = before()
        .map(|edit| edit.old_range.end - edit.old_range.start)
        .sum();
    new_offset + went - came
}

/// Each `part` in `tile.touched_parts` is sorted, disjoint, non-vacant, and
/// readable alone through `tile_nodes_in`; every untouched interval of
/// `after \ touched_parts` reads part-for-part as its shifted pre-edit
/// counterpart in `old`.
fn check_part(
    source: &str,
    (old, was): (&Snapshot, Option<usize>),
    (new, now): (&Snapshot, Option<usize>),
    tile: &markdown_core::session::TileDelta,
    text_edits: &[CommittedEdit],
) {
    let Some(after) = tile.after else {
        assert!(
            tile.touched_parts.is_empty(),
            "parts of no tile in {source:?}: {tile:?}"
        );
        return;
    };
    let now = now.expect("expected a tile");
    assert!(
        !tile.touched_parts.is_empty(),
        "expected touched_parts on {tile:?} in {source:?}"
    );
    let mut prev_end: Option<usize> = None;
    for &part in &tile.touched_parts {
        assert!(
            after.start <= part.start && part.start < part.end && part.end <= after.end,
            "{tile:?} in {source:?}"
        );
        if let Some(pe) = prev_end {
            assert!(
                pe < part.start,
                "overlapping or adjacent touched_parts in {tile:?} of {source:?}"
            );
        }
        prev_end = Some(part.end);
        assert_eq!(
            new.tile_nodes_in(now, part).map(|nodes| nodes.bounds),
            Some(part),
            "{part:?} of {tile:?} is read alone in {source:?}"
        );
    }

    let (Some(before), Some(was)) = (tile.before, was) else {
        assert_eq!(
            &*tile.touched_parts,
            &[after],
            "a tile that came, in {source:?}"
        );
        return;
    };

    let mut intervals: Vec<Bounds> = Vec::new();
    let mut cursor = after.start;
    for &part in &tile.touched_parts {
        if cursor < part.start {
            intervals.push(Bounds::new(cursor, part.start));
        }
        cursor = part.end;
    }
    if cursor < after.end {
        intervals.push(Bounds::new(cursor, after.end));
    }

    let old_whole_depth = old.tile_nodes(was).map_or(0, |n| n.path.len());
    let new_whole_depth = new.tile_nodes(now).map_or(0, |n| n.path.len());

    for two in intervals {
        assert!(
            !text_edits.iter().any(|edit| meets(edit.new_range, two)),
            "untouched interval {two:?} meets text edit in {tile:?} of {source:?}"
        );
        let old_start = old_offset_before_edits(two.start, text_edits);
        let one = Bounds::new(old_start, old_start + (two.end - two.start));
        assert!(
            before.start <= one.start && one.end <= before.end,
            "mapped untouched {one:?} outside {before:?} for {tile:?} in {source:?}"
        );
        let mut at = two.start;
        while at < two.end {
            let now_part = look_in(new, now, Bounds::new(at, at), new_whole_depth);
            let back = one.start + (at - two.start);
            assert_eq!(
                look_in(old, was, Bounds::new(back, back), old_whole_depth),
                now_part,
                "{tile:?}: the part at {at} outside touched_parts reads otherwise in {source:?}"
            );
            at += now_part.size;
        }
        assert_eq!(
            clip(old, was, one, one.start),
            clip(new, now, two, two.start),
            "{tile:?} outside touched_parts in {source:?}"
        );
        assert_eq!(
            &old.text()[one.start..one.end],
            &new.text()[two.start..two.end],
            "{tile:?} outside touched_parts in {source:?}"
        );
    }
}

fn collect_tables(root: &Node) -> BTreeMap<(usize, usize), Vec<Flow>> {
    let mut out = BTreeMap::new();
    let mut stack = vec![root];
    while let Some(node) = stack.pop() {
        if let Kind::Table { columns, .. } = &node.kind {
            out.insert((node.span.start, node.span.end), columns.clone());
        }
        stack.extend(node.owned());
    }
    out
}

/// A2.1-Tile & A2.1-Container:
/// - `diff.tiles` is complete and tight for tile-own changes (`Text`, `Structure`, `Reference`).
/// - `diff.containers` is complete and tight for surviving enclosing container shell changes.
#[allow(clippy::too_many_lines)]
pub fn check_diff(source: &str, old: &Snapshot, new: &Snapshot, diff: &EditDiff) {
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
    let mut listed = BTreeMap::new();
    let mut last = None;
    for tile in &diff.tiles {
        assert!(
            listed.insert(tile.owner, tile.clone()).is_none(),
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
        check_part(source, (old, was), (new, now), tile, &diff.text_edits);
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
        let (was, before_labels, expected) = match old.tile_index_of(owner) {
            Some(at) => {
                let before = look(old, at);
                let mut expected = vec![];
                let shape = before.shape == after.shape;
                if !shape
                    || before.size != after.size
                    || before.cut_heads != after.cut_heads
                    || before.nodes != after.nodes
                    || before.piece != after.piece
                    || before.tokens != after.tokens
                {
                    expected.push(Cause::Structure);
                }
                let labels: Vec<&String> = before.labels.iter().chain(&after.labels).collect();
                let refers_now = labels.into_iter().any(other);
                (
                    old.tile_bounds_at(at),
                    before.labels,
                    (expected, refers_now),
                )
            }
            None => (None, Vec::new(), (vec![Cause::Structure], false)),
        };
        let (mut causes, refers) = expected;
        if touched(was, now) {
            causes.push(Cause::Text);
        }
        let found = listed.get(&owner);
        if causes.is_empty() && !refers {
            assert!(
                found.is_none(),
                "tile {index} is as it was, and listed as {found:?}, in {source:?}"
            );
            continue;
        }
        let found = found.unwrap_or_else(|| {
            panic!(
                "tile {index} at {now:?} changed ({causes:?}, {refers}) and is not listed, of {source:?}: {:?}",
                diff.tiles
            )
        });
        for cause in [Cause::Text, Cause::Structure] {
            assert_eq!(
                found.causes.has(cause),
                causes.contains(&cause),
                "{cause:?} of tile {index} ({found:?}) in {source:?}"
            );
        }
        assert_eq!(
            found.causes.has(Cause::Reference),
            refers,
            "Reference of tile {index} ({found:?}, was={was:?}, now={now:?}, labels={:?}) in {source:?}",
            (&before_labels, &after.labels)
        );
    }

    // Validate `A2.1-Container` ordering, structural validity, completeness, and tightness!
    let mut seen_containers = BTreeSet::new();
    let mut last_container: Option<(usize, u16)> = None;
    for item in &diff.containers {
        assert!(
            !item.altered_fields.is_vacant(),
            "vacant altered_fields in {item:?} of {source:?}"
        );
        assert!(
            seen_containers.insert((item.opener_owner, item.depth)),
            "duplicate container delta {item:?} in {source:?}"
        );
        let key = (item.bounds.start, item.depth);
        assert!(
            last_container.is_none_or(|prev| prev <= key),
            "containers out of order in {source:?}: {:?}",
            diff.containers
        );
        last_container = Some(key);
        let op_tile = new.tile_index_of(item.opener_owner).unwrap_or_else(|| {
            panic!(
                "container opener {:?} absent in {source:?}",
                item.opener_owner
            )
        });
        assert_eq!(
            new.container_bounds(op_tile, item.depth),
            Some(item.bounds),
            "container bounds mismatch for {item:?} in {source:?}"
        );
    }

    if old.profile().id() != new.profile().id() {
        return;
    }

    let old_tables = collect_tables(&old.materialize_ast());
    let new_tables = collect_tables(&new.materialize_ast());
    let mut witnessed: BTreeMap<(OwnerId, u16), ShellFields> = BTreeMap::new();

    for (now_idx, owner) in new.block_owners().into_iter().enumerate() {
        let Some(was_idx) = old.tile_index_of(owner) else {
            continue;
        };
        if listed
            .get(&owner)
            .is_some_and(|t| t.causes.has(Cause::Structure))
        {
            continue;
        }
        let old_nodes = old.tile_nodes(was_idx).expect("old tile");
        let new_nodes = new.tile_nodes(now_idx).expect("new tile");
        assert_eq!(
            old_nodes.path.len(),
            new_nodes.path.len(),
            "surviving non-Structure tile {now_idx} path depth changed in {source:?}"
        );
        for (depth, (old_head, new_head)) in old_nodes.path.iter().zip(&new_nodes.path).enumerate()
        {
            let depth_u16 = u16::try_from(depth).expect("small depth");
            let old_cb = old
                .container_bounds(was_idx, depth_u16)
                .expect("old container bounds");
            let new_cb = new
                .container_bounds(now_idx, depth_u16)
                .expect("new container bounds");
            let same_cols = if matches!(new_head.shell.kind, Kind::Table { .. }) {
                old_tables.get(&(old_cb.start, old_cb.end))
                    == new_tables.get(&(new_cb.start, new_cb.end))
            } else {
                true
            };
            let expected_fields = test_diff_shell_fields(old_head, new_head, same_cols);
            if !expected_fields.is_vacant() {
                let matched = diff
                    .containers
                    .iter()
                    .find(|c| c.depth == depth_u16 && c.bounds == new_cb)
                    .unwrap_or_else(|| {
                        panic!(
                            "missing ContainerDelta for tile {now_idx} at depth {depth_u16} ({new_cb:?}, {expected_fields:?}) in {source:?}: {:?}",
                            diff.containers
                        )
                    });
                assert_eq!(
                    matched.altered_fields.bits() & expected_fields.bits(),
                    expected_fields.bits(),
                    "ContainerDelta {matched:?} lacks {expected_fields:?} for tile {now_idx} in {source:?}"
                );
                let slot = witnessed
                    .entry((matched.opener_owner, depth_u16))
                    .or_insert(ShellFields::NONE);
                *slot = slot.union(expected_fields);
            }
        }
    }

    for item in &diff.containers {
        let seen_fields = witnessed
            .get(&(item.opener_owner, item.depth))
            .copied()
            .unwrap_or(ShellFields::NONE);
        assert_eq!(
            seen_fields,
            item.altered_fields,
            "unwitnessed or over-reported ContainerDelta {item:?} (witnessed {seen_fields:?}) in {source:?}"
        );
    }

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
