//! Checks of the tile look of a snapshot against its canonical tree
//! (`docs/architecture/editor-integration.md` A1.1 to A1.3, A2.2b).

use markdown_core::ast::{Bounds, Kind, Node};
use markdown_core::session::{
    Class, ContainerHead, ContainerProps, Mark, MarkRole, MarkState, Partner, Snapshot, TileNodes,
    Token, TokenOwner,
};

fn narrow(index: usize) -> u16 {
    u16::try_from(index).expect("expected a small index")
}

fn narrow_wide(index: usize) -> u32 {
    u32::try_from(index).expect("expected a small index")
}

fn holds(outer: Bounds, inner: Bounds) -> bool {
    outer.start <= inner.start && inner.end <= outer.end
}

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
        ContainerProps::Paragraph => "Paragraph",
        ContainerProps::Heading { .. } => "Heading",
        ContainerProps::TableRow { .. } => "TableRow",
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
        // The columns that the tile has cells in: a row in it tells which.
        (ContainerProps::Table { columns }, Kind::Table { columns: other, .. }) => {
            columns.is_empty()
                || other
                    .windows(columns.len())
                    .any(|part| part == &columns[..])
        }
        (ContainerProps::TableRow { .. }, Kind::TableRow { .. }) => true,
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
        | (ContainerProps::DefinitionList, Kind::DefinitionList { .. })
        | (ContainerProps::Paragraph, Kind::Paragraph { .. }) => true,
        (ContainerProps::Heading { level }, Kind::Heading { level: other, .. }) => level == other,
        (ContainerProps::Footnote { label }, Kind::Footnote { label: other, .. }) => label == other,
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
pub fn check_nodes(source: &str, snapshot: &Snapshot) {
    let document = snapshot.materialize_ast();
    let mut all = vec![];
    walk(&document, &mut all);
    let mut seen = std::collections::BTreeSet::new();
    seen.insert(core::ptr::from_ref(&document) as usize);
    let mut pieces: Vec<(Bounds, String)> = vec![];
    let mut at = 0;
    let owners = snapshot.block_owners();
    assert_eq!(owners.len(), snapshot.tile_count());
    assert_eq!(snapshot.tile_at_byte(source.len() + 1), None);
    assert_eq!(
        snapshot.tile_at_byte(source.len()),
        snapshot.tile_count().checked_sub(1)
    );
    assert!(snapshot.tile_nodes(snapshot.tile_count()).is_none());
    assert!(snapshot.tile_tokens(snapshot.tile_count()).is_none());
    for (tile, owner) in owners.iter().copied().enumerate() {
        let nodes = snapshot.tile_nodes(tile).expect("expected a tile");
        assert_eq!(
            snapshot.tile_index_of(owner),
            Some(tile),
            "tile of owner in {source:?}"
        );
        assert_eq!(snapshot.tile_at_byte(nodes.bounds.start), Some(tile));
        assert_eq!(snapshot.tile_at_byte(nodes.bounds.end - 1), Some(tile));
        assert_eq!(nodes.bounds.start, at, "tile start in {source:?}");
        at = nodes.bounds.end;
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
            // The path is a chain: each container is in the one before.
            let outer: &Node = found.last().copied().unwrap_or(&document);
            assert!(
                outer
                    .owned()
                    .iter()
                    .any(|inner| core::ptr::eq(*inner, node.unwrap())),
                "head {index} of tile {tile} is not in the one before in {source:?}"
            );
            // A part of a row: the cells of the tile are those of the row
            // from its column on, and the columns those of these cells.
            if let ContainerProps::TableRow {
                head: first,
                column,
            } = head.props
            {
                let (Kind::Table { columns, head, .. }, Kind::TableRow { cells }) =
                    (&outer.kind, &node.unwrap().kind)
                else {
                    panic!("expected a row in a table in {source:?}");
                };
                assert_eq!(
                    head.iter().any(|row| core::ptr::eq(row, node.unwrap())),
                    first,
                    "head row of tile {tile} in {source:?}"
                );
                // A cell past the columns of the table is no cell of it.
                let from = (column as usize).min(cells.len());
                let to = from + nodes.nodes.len();
                assert_eq!(
                    cells.get(from..to),
                    Some(&nodes.nodes[..]),
                    "cells of tile {tile} in {source:?}"
                );
                let ContainerProps::Table { columns: part } = &nodes.path[index - 1].props else {
                    panic!("expected a table around a row in {source:?}");
                };
                assert_eq!(
                    columns.get(from..to),
                    Some(&part[..]),
                    "columns of tile {tile} in {source:?}"
                );
            }
            found.push(node.unwrap());
            seen.insert(core::ptr::from_ref(node.unwrap()) as usize);
            if let Some(opener) = head.opener {
                assert_eq!(opener.bounds.start, bounds.start);
                assert!(opener.bounds.end <= nodes.bounds.end);
            }
        }
        // The nodes are the head nodes of each container that starts
        // here, and then the nodes in the last container.
        let mut roots = vec![];
        for (index, head) in nodes.path.iter().enumerate() {
            let count = head.opener.map_or(0, |opener| opener.head_nodes as usize);
            roots.extend(core::iter::repeat_n(Some(index), count));
        }
        assert!(roots.len() <= nodes.nodes.len(), "head nodes in {source:?}");
        roots.resize(nodes.nodes.len(), nodes.path.len().checked_sub(1));
        for (node, root) in nodes.nodes.iter().zip(&roots) {
            let outer = root.map_or(&document, |head| found[head]);
            let inner = outer.owned().into_iter().find(|inner| *inner == node);
            assert!(
                inner.is_some(),
                "root {node:?} of tile {tile} is not in {:?} in {source:?}\n{document:#?}",
                root.map(|head| &nodes.path[head])
            );
            let mut list = vec![];
            walk(inner.unwrap(), &mut list);
            seen.extend(
                list.into_iter()
                    .map(|node| core::ptr::from_ref(node) as usize),
            );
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
pub fn check_tokens(source: &str, snapshot: &Snapshot) {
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
        assert_eq!(
            at, nodes.bounds.end,
            "tokens cover tile {tile} in {source:?}"
        );
        check_parts(source, snapshot, tile, &nodes, &tokens);
    }
    assert_eq!(at, source.len());
}

/// What a token is, but for where its partner is among the tokens.
type Sort = (u8, Option<(MarkRole, MarkState, bool)>);

fn sort(class: Class) -> Sort {
    match class {
        Class::Content => (0, None),
        Class::Prefix => (1, None),
        Class::Space => (2, None),
        Class::Literal => (3, None),
        Class::Delimiter(mark) => (4, Some((mark.role, mark.state, mark.partner.is_some()))),
    }
}

/// The tokens `list` as far as they are in `part`.
fn clip(list: &[Token], part: Bounds) -> Vec<(Bounds, Sort)> {
    list.iter()
        .filter_map(|token| {
            let start = token.bounds.start.max(part.start);
            let end = token.bounds.end.min(part.end);
            (start < end).then(|| (Bounds::new(start, end), sort(token.class)))
        })
        .collect()
}

/// The parts of `tile` that are read alone are read as the tile is: each
/// is read from a place in it, the parts follow each other and cover the
/// tile, and the tokens of a part are those of the tile in it.
fn check_parts(
    source: &str,
    snapshot: &Snapshot,
    tile: usize,
    whole: &TileNodes,
    tokens: &[Token],
) {
    let all = whole.bounds;
    assert_eq!(
        snapshot.tile_nodes_in(tile, all).as_ref(),
        Some(whole),
        "the whole of tile {tile} in {source:?}"
    );
    assert!(snapshot
        .tile_nodes_in(tile, Bounds::new(all.start, all.end + 1))
        .is_none());
    assert!(snapshot
        .tile_tokens_in(tile, Bounds::new(all.end + 1, all.end + 1))
        .is_none());
    if all.start > 0 {
        assert!(snapshot
            .tile_tokens_in(tile, Bounds::new(all.start - 1, all.start))
            .is_none());
    }
    let mut at = all.start;
    let mut before: Option<Bounds> = None;
    while at < all.end {
        let place = Bounds::new(at, at);
        let nodes = snapshot
            .tile_nodes_in(tile, place)
            .expect("expected a part");
        let list = snapshot
            .tile_tokens_in(tile, place)
            .expect("expected a part");
        let part = nodes.bounds;
        assert_eq!(part.start, at, "parts of tile {tile} in {source:?}");
        assert!(at < part.end && part.end <= all.end);
        assert_eq!(
            clip(&list, part),
            clip(tokens, part),
            "tokens of {part:?} of tile {tile} in {source:?}"
        );
        assert_eq!(
            list.first().map(|token| token.bounds.start),
            Some(part.start)
        );
        assert_eq!(list.last().map(|token| token.bounds.end), Some(part.end));
        // The containers of the tile are around the part, and one more
        // where the part is of a block that the tile holds whole.
        assert!(
            nodes.path.len() >= whole.path.len() && nodes.path.len() <= whole.path.len() + 2,
            "path of {part:?} of tile {tile} in {source:?}"
        );
        // A node starts in the part: one that an identifier line names
        // ends with that line.
        for node in &nodes.nodes {
            assert!(
                part.start <= node.span.start && node.span.start <= part.end,
                "{node:?} outside {part:?} in {source:?}"
            );
        }
        for (index, token) in list.iter().enumerate() {
            if let Class::Delimiter(Mark {
                partner: Some(Partner::Local(other)),
                ..
            }) = token.class
            {
                let mate = list.get(other as usize).expect("expected a partner");
                assert!(
                    matches!(
                        mate.class,
                        Class::Delimiter(Mark { partner: Some(Partner::Local(back)), .. })
                            if back as usize == index
                    ),
                    "partner of {token:?} in {part:?} in {source:?}"
                );
            }
        }
        // Two parts are read as one from bounds that meet both.
        if let Some(last) = before {
            let both = Bounds::new(last.end - 1, part.start + 1);
            let read = snapshot.tile_tokens_in(tile, both).expect("expected parts");
            let hull = Bounds::new(last.start, part.end);
            assert_eq!(
                snapshot.tile_nodes_in(tile, both).map(|nodes| nodes.bounds),
                Some(hull)
            );
            assert_eq!(
                clip(&read, hull),
                clip(tokens, hull),
                "{hull:?} in {source:?}"
            );
        }
        before = Some(part);
        at = part.end;
    }
}

/// The tiles, tile nodes and tokens of `left` are those of `right`.
pub fn check_same(source: &str, left: &Snapshot, right: &Snapshot) {
    assert_eq!(left.tile_count(), right.tile_count(), "tiles of {source:?}");
    for tile in 0..left.tile_count() {
        assert_eq!(
            left.tile_nodes(tile),
            right.tile_nodes(tile),
            "nodes of tile {tile} of {source:?}"
        );
        assert_eq!(
            left.tile_tokens(tile),
            right.tile_tokens(tile),
            "tokens of tile {tile} of {source:?}"
        );
    }
}
