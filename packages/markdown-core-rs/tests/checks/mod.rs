//! Checks of the tile look of a snapshot against its canonical tree
//! (`docs/architecture/editor-integration.md` A1.1 to A1.3, A2.2b).

use markdown_core::ast::{Bounds, Fields, Kind, Node};
use markdown_core::session::{
    Class, Mark, MarkRole, MarkState, NodeHead, Partner, Snapshot, TileNodes, Token, TokenOwner,
};
use markdown_core_oracle::baseline_parse;

fn narrow(index: usize) -> u16 {
    u16::try_from(index).expect("expected a small index")
}

fn narrow_wide(index: usize) -> u32 {
    u32::try_from(index).expect("expected a small index")
}

fn holds(outer: Bounds, inner: Bounds) -> bool {
    outer.start <= inner.start && inner.end <= outer.end
}

/// Whether `head` has the fields of `node`, and holds none of its nodes.
fn same(head: &NodeHead, node: &Node) -> bool {
    let shell = &head.shell;
    if shell.anchor != node.anchor
        || shell.attributes != node.attributes
        || !shell.owned().is_empty()
    {
        return false;
    }
    let lone = head.slot == 0;
    // A fence closes a fenced code block, a formula block and a directive.
    let fenced = matches!(
        shell.kind,
        Kind::CodeBlock { .. } | Kind::FormulaBlock { .. } | Kind::DirectiveBlock { .. }
    );
    if !fenced && !head.closed {
        return false;
    }
    match (&shell.kind, &node.kind) {
        (
            Kind::Callout {
                variant, collapsed, ..
            },
            Kind::Callout {
                variant: other,
                collapsed: folded,
                ..
            },
        ) => variant == other && collapsed == folded && head.slot <= 1,
        (
            Kind::List {
                flavor,
                start,
                delimiter,
                tight,
                ..
            },
            Kind::List {
                flavor: one,
                start: two,
                delimiter: three,
                tight: four,
                ..
            },
        ) => flavor == one && start == two && delimiter == three && tight == four && lone,
        (Kind::ListItem { status, .. }, Kind::ListItem { status: other, .. }) => {
            status == other && lone
        }
        // Table shell columns are empty on ordinal-free `NodeHead`; `part_table_columns` provides them.
        (Kind::Table { columns, .. }, Kind::Table { .. }) => head.slot <= 1 && columns.is_empty(),
        (Kind::TableRow { .. }, Kind::TableRow { .. }) => head.slot == 0,
        (
            Kind::CodeBlock {
                info,
                language,
                literal,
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
        ) => {
            info == one
                && language == two
                && fenced == three
                && closed == four
                && head.closed == *closed
                && literal.is_empty()
                && lone
        }
        (Kind::FormulaBlock { literal }, Kind::FormulaBlock { .. })
        | (Kind::HtmlBlock { literal }, Kind::HtmlBlock { .. })
        | (Kind::Comment { literal }, Kind::Comment { .. }) => literal.is_empty() && lone,
        // A head tells of no field of the metadata.
        (Kind::Metadata { fields }, Kind::Metadata { .. }) => **fields == Fields::default() && lone,
        (Kind::DefinitionList { .. }, Kind::DefinitionList { .. })
        | (Kind::Paragraph { .. }, Kind::Paragraph { .. }) => lone,
        (Kind::Heading { level, .. }, Kind::Heading { level: other, .. }) => level == other && lone,
        (Kind::Footnote { label, .. }, Kind::Footnote { label: other, .. }) => {
            label == other && lone
        }
        (Kind::DirectiveBlock { name, .. }, Kind::DirectiveBlock { name: other, .. }) => {
            name == other && head.slot == 1
        }
        (
            Kind::Definition { compact, .. },
            Kind::Definition {
                compact: other,
                bodies,
                ..
            },
        ) => compact == other && (1..=bodies.len()).contains(&(head.slot as usize)),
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
            let node = all
                .iter()
                .copied()
                .find(|node| node.span == bounds && same(head, node));
            // No head tells where its node is.
            assert_eq!(
                head.shell.span,
                Bounds::new(0, 0),
                "span of head {index} {head:?} of tile {tile} in {source:?}"
            );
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
                        head.shell.kind,
                        Kind::CodeBlock { .. }
                            | Kind::FormulaBlock { .. }
                            | Kind::HtmlBlock { .. }
                            | Kind::Comment { .. }
                            | Kind::Metadata { .. }
                    )
                })
                .expect("expected a leaf of lines for a piece");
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
                        Kind::CodeBlock { .. }
                            | Kind::FormulaBlock { .. }
                            | Kind::HtmlBlock { .. }
                            | Kind::Comment { .. }
                            | Kind::Metadata { .. }
                    )
            })
            .expect("expected a leaf of lines");
        match &node.kind {
            Kind::CodeBlock { literal: whole, .. } | Kind::HtmlBlock { literal: whole } => {
                assert_eq!(&literal, whole, "pieces in {source:?}");
            }
            // The lines of a comment block are between its fences.
            Kind::Comment { literal: whole }
                if source[bounds.start..].trim_start().starts_with("%%") =>
            {
                assert_eq!(&literal, whole, "pieces in {source:?}");
            }
            // The lines of HTML that is a comment hold its sequences.
            Kind::Comment { literal: whole } => {
                let lines = literal.trim_matches(trim);
                assert!(lines.starts_with("<!--") && lines.ends_with("-->"));
                assert_eq!(&lines[4..(lines.len() - 3).max(4)], whole, "{source:?}");
            }
            Kind::FormulaBlock { literal: whole } => {
                assert_eq!(literal.trim_matches(trim), whole, "pieces in {source:?}");
            }
            // The lines of frontmatter are between its fences.
            Kind::Metadata { .. } => {
                let alone = baseline_parse(&format!("---\n{literal}---\n"));
                let Kind::Document { metadata, .. } = &alone.kind else {
                    unreachable!("expected a document");
                };
                let whole = metadata.as_ref().map(|node| &node.kind);
                assert_eq!(whole, Some(&node.kind), "pieces in {source:?}");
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
                match partner {
                    Partner::Local(mate) => {
                        assert_eq!((far, other), (tile, mate), "a pair in {source:?}");
                        let mate = &tokens[mate as usize];
                        assert_eq!(mate.owner, token.owner, "owners of a pair in {source:?}");
                        assert_ne!(role, MarkRole::Inner);
                    }
                    Partner::Container(_) => {
                        assert_ne!(far, tile, "the fences of a split block in {source:?}");
                    }
                    Partner::Apart => panic!("a whole tile holds each pair in {source:?}"),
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

/// The delimiters of `list`, the tokens of the part `part` of a tile, pair
/// as those of the tile, `tokens`, do: each with the same one, which the
/// part holds, or is told to be past the end of it that it is.
fn check_pairs(source: &str, list: &[Token], part: Bounds, tokens: &[Token]) {
    for token in list {
        let Class::Delimiter(Mark {
            partner: Some(partner),
            role,
            ..
        }) = token.class
        else {
            continue;
        };
        let whole = tokens
            .iter()
            .find(|other| other.bounds.start == token.bounds.start)
            .unwrap_or_else(|| panic!("{token:?} of {part:?} is no token in {source:?}"));
        let Class::Delimiter(Mark {
            partner: Some(other),
            ..
        }) = whole.class
        else {
            panic!("{token:?} of {part:?} pairs in the part alone in {source:?}");
        };
        match (partner, other) {
            (Partner::Local(near), Partner::Local(far)) => assert_eq!(
                list[near as usize].bounds, tokens[far as usize].bounds,
                "the partner of {token:?} in {part:?} in {source:?}"
            ),
            // A leaf that the tile holds whole is a container of a part of
            // it: its other sequence is at the other end of it.
            (Partner::Apart | Partner::Container(_), Partner::Local(far)) => {
                let mate = tokens[far as usize].bounds;
                let past = match role {
                    MarkRole::Open => part.end <= mate.start,
                    MarkRole::Close => mate.end <= part.start,
                    MarkRole::Inner => false,
                };
                assert!(
                    past,
                    "{token:?} of {part:?} pairs with {mate:?} in {source:?}"
                );
            }
            (Partner::Container(_), Partner::Container(_)) => {}
            _ => panic!("{token:?} of {part:?} is {whole:?} in {source:?}"),
        }
    }
}

fn same_kind_shape(left: &Kind, right: &Kind) -> bool {
    if core::mem::discriminant(left) != core::mem::discriminant(right) {
        return false;
    }
    match (left, right) {
        (Kind::Document { metadata: a, .. }, Kind::Document { metadata: b, .. }) => {
            a.is_some() == b.is_some()
        }
        (
            Kind::Callout {
                collapsed: ca,
                title: ta,
                ..
            },
            Kind::Callout {
                collapsed: cb,
                title: tb,
                ..
            },
        ) => ca == cb && ta.is_some() == tb.is_some(),
        (Kind::Heading { level: a, .. }, Kind::Heading { level: b, .. }) => a == b,
        (
            Kind::List {
                flavor: fa,
                start: sa,
                delimiter: da,
                tight: ta,
                ..
            },
            Kind::List {
                flavor: fb,
                start: sb,
                delimiter: db,
                tight: tb,
                ..
            },
        ) => fa == fb && sa == sb && da == db && ta == tb,
        (Kind::ListItem { status: a, .. }, Kind::ListItem { status: b, .. }) => a == b,
        (
            Kind::CodeBlock {
                fenced: fa,
                closed: ca,
                ..
            },
            Kind::CodeBlock {
                fenced: fb,
                closed: cb,
                ..
            },
        ) => fa == fb && ca == cb,
        (Kind::Table { columns: a, .. }, Kind::Table { columns: b, .. }) => a == b,
        (Kind::Formula { mode: a, .. }, Kind::Formula { mode: b, .. }) => a == b,
        (
            Kind::Definition {
                bodies: ba,
                compact: ca,
                ..
            },
            Kind::Definition {
                bodies: bb,
                compact: cb,
                ..
            },
        ) => ca == cb && ba.len() == bb.len(),
        (Kind::DirectiveBlock { label: a, .. }, Kind::DirectiveBlock { label: b, .. })
        | (Kind::Directive { label: a, .. }, Kind::Directive { label: b, .. }) => {
            a.is_some() == b.is_some()
        }
        _ => true,
    }
}

fn same_node_shape(full: &Node, omit: &Node) -> bool {
    let mut stack = vec![(full, omit)];
    while let Some((a, b)) = stack.pop() {
        if a.span != b.span
            || a.anchor.is_some() != b.anchor.is_some()
            || !same_kind_shape(&a.kind, &b.kind)
        {
            return false;
        }
        let ka = a.owned();
        let kb = b.owned();
        if ka.len() != kb.len() {
            return false;
        }
        for (ca, cb) in ka.into_iter().zip(kb) {
            stack.push((ca, cb));
        }
    }
    true
}

fn check_skeleton(source: &str, tile: usize, full: &TileNodes, omit: &TileNodes) {
    assert_eq!(
        full.bounds, omit.bounds,
        "OmitText bounds mismatch on tile {tile} in {source:?}"
    );
    assert_eq!(
        full.piece.as_ref().map(|p| p.bounds),
        omit.piece.as_ref().map(|p| p.bounds),
        "OmitText piece bounds mismatch on tile {tile} in {source:?}"
    );
    assert_eq!(
        full.path.len(),
        omit.path.len(),
        "OmitText path arity mismatch on tile {tile} ({:?}) in {source:?}\nfull: {:#?}\nomit: {:#?}",
        full.bounds,
        full.path,
        omit.path
    );
    for (idx, (fh, oh)) in full.path.iter().zip(&omit.path).enumerate() {
        assert!(
            fh.slot == oh.slot
                && fh.closed == oh.closed
                && fh.opener == oh.opener
                && same_node_shape(&fh.shell, &oh.shell),
            "OmitText head[{idx}] mismatch on tile {tile} ({:?}) in {source:?}\nfull: {fh:#?}\nomit: {oh:#?}",
            full.bounds
        );
    }
    assert_eq!(
        full.nodes.len(),
        omit.nodes.len(),
        "OmitText node arity mismatch on tile {tile} ({:?}) in {source:?}\nfull: {:#?}\nomit: {:#?}",
        full.bounds,
        full.nodes,
        omit.nodes
    );
    for (idx, (fn_i, on_i)) in full.nodes.iter().zip(&omit.nodes).enumerate() {
        assert!(
            same_node_shape(fn_i, on_i),
            "OmitText node[{idx}] shape mismatch on tile {tile} ({:?}) in {source:?}\nfull: {fn_i:#?}\nomit: {on_i:#?}",
            full.bounds
        );
    }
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
    let whole_omit = snapshot
        .tile_skeleton_in(tile, all)
        .expect("expected OmitText skeleton for whole tile");
    check_skeleton(source, tile, whole, &whole_omit);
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
    // The nodes of the tile by their ordinal, in pre-order.
    let mut flat: Vec<&Node> = vec![];
    let mut left: Vec<&Node> = whole.nodes.iter().rev().collect();
    while let Some(node) = left.pop() {
        flat.push(node);
        left.extend(node.owned().into_iter().rev());
    }
    let mut at = all.start;
    let mut before: Option<Bounds> = None;
    while at < all.end {
        let place = Bounds::new(at, at);
        let nodes = snapshot
            .tile_nodes_in(tile, place)
            .expect("expected a part");
        let omit_nodes = snapshot
            .tile_skeleton_in(tile, place)
            .expect("expected an OmitText part");
        check_skeleton(source, tile, &nodes, &omit_nodes);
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
        check_pairs(source, &list, part, tokens);
        // A token of a node of the tile is of a node of the part too: what
        // the part holds of an inline node or a cell is a node of it, not a
        // container. Only a node that the path of the part heads is one.
        // Whitespace that starts a line of the part is before the share of
        // a node that goes on there.
        for token in tokens {
            let TokenOwner::Node(ordinal) = token.owner else {
                continue;
            };
            let kind = flat.get(ordinal as usize).map(|node| &node.kind);
            let headed = nodes.path.iter().any(|head| {
                kind.is_some_and(|kind| {
                    core::mem::discriminant(kind) == core::mem::discriminant(&head.shell.kind)
                })
            });
            if token.bounds.start < part.start
                || token.bounds.end > part.end
                || headed
                || source[token.bounds.start..token.bounds.end]
                    .trim()
                    .is_empty()
            {
                continue;
            }
            let found = list
                .iter()
                .find(|other| other.bounds == token.bounds)
                .map(|other| other.owner);
            assert!(
                matches!(found, Some(TokenOwner::Node(_))),
                "owner of {token:?} in {part:?} of tile {tile} in {source:?}: {found:?}"
            );
        }
        // A token that a node or a container of the tile owns is owned in
        // each part that has a share of it: the rest of a line that a cut
        // parts is of what the line is of.
        for token in tokens {
            if token.owner == TokenOwner::Tile {
                continue;
            }
            for other in list.iter().filter(|other| {
                other.bounds.start < token.bounds.end && token.bounds.start < other.bounds.end
            }) {
                assert_ne!(
                    other.owner,
                    TokenOwner::Tile,
                    "owner of {other:?} in {part:?} of tile {tile} in {source:?}, of {token:?}"
                );
            }
        }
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
        // A row is a head of a part of it alone: its cells are the nodes,
        // the table before it shows their columns, and tells whether the
        // row is its head, as the tile does with the row whole.
        let row = nodes
            .path
            .iter()
            .position(|head| matches!(head.shell.kind, Kind::TableRow { .. }));
        assert!(
            whole
                .path
                .iter()
                .all(|head| !matches!(head.shell.kind, Kind::TableRow { .. })),
            "a row around tile {tile} in {source:?}"
        );
        if let Some(at) = row {
            let table = &nodes.path[at - 1];
            let Kind::Table { columns, .. } = &table.shell.kind else {
                panic!("expected a table around a row in {source:?}");
            };
            assert!(
                columns.is_empty(),
                "shell columns must be empty in {source:?}"
            );
            let (from_col, part_cols) =
                snapshot.part_table_columns(tile, part).unwrap_or_else(|| {
                    panic!("expected part_table_columns for {part:?} in {source:?}")
                });
            assert!(
                part_cols.len() <= nodes.nodes.len(),
                "columns in {source:?}"
            );
            for (cell_idx, cell_node) in nodes.nodes.iter().enumerate() {
                if cell_node.span.start < cell_node.span.end
                    && (cell_idx == 0 || nodes.nodes[cell_idx - 1].span != cell_node.span)
                {
                    let mid =
                        cell_node.span.start + (cell_node.span.end - cell_node.span.start) / 2;
                    for probe_at in [cell_node.span.start, mid, cell_node.span.end - 1] {
                        let taken_in_later_pad = nodes.nodes[cell_idx + 1..].iter().any(|later| {
                            later.span != cell_node.span
                                && later.span.start <= probe_at
                                && probe_at < later.span.end
                        });
                        if taken_in_later_pad {
                            continue;
                        }
                        let found_col = snapshot.cell_column_at(tile, probe_at);
                        assert_eq!(
                            found_col,
                            Some(from_col + narrow_wide(cell_idx)),
                            "cell_column_at({probe_at}) on {part:?} in {source:?}"
                        );
                    }
                }
            }
            assert_eq!(
                table.slot == 0,
                whole.path[at - 1]
                    .opener
                    .is_some_and(|opener| opener.head_nodes == 1),
                "head row of {part:?} of tile {tile} in {source:?}"
            );
        }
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
    let bounds = |snap: &Snapshot| -> Vec<(usize, usize)> {
        (0..snap.tile_count())
            .filter_map(|tile| snap.tile_bounds_at(tile))
            .map(|bounds| (bounds.start, bounds.end))
            .collect()
    };
    assert_eq!(bounds(left), bounds(right), "tiles of {source:?}");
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
