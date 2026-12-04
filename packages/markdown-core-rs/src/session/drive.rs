//! The one walk over the items of tiles that makes nodes of them.
//!
//! The items of a stretch of tiles open containers, put nodes in them and
//! close them. The peers of a scope that fuse ([`peer_fuses`]) make one
//! node together: a run. [`ScopeDriver`] walks the items of a stretch once,
//! with no recursion, and hands each container to a [`ScopeSink`] as a
//! [`Head`] and the nodes right in it, innermost first.
//!
//! What a run is as a whole is the sum of its parts
//! ([`TileStats::combine`]). The driver sums up the parts that pass by; for
//! a run that goes on before or after the stretch, the tiles have the sum
//! ([`Reader::peers`]). So the whole document and one tile are read by the
//! same walk: the document is the stretch that no run leaves.
//!
//! [`peer_fuses`]: crate::session::scope::peer_fuses

use crate::ast::{Attributes, Bounds, Flow, Kind, Node};
use crate::session::read::{
    ContainerHead, ContainerOpener, ContainerProps, DefInfo, Reader, Whole,
};
use crate::session::scope::{LeftBorder, TileStats};
use crate::session::tree::{clone_shifted, CloseTail, OpenHead, Spot, TileItem, TileNode};
use core::ops::Range;

const BLOCK_WHITESPACE: &[char] = &[' ', '\t', '\n', '\r'];

/// A container, as the stretch that was walked sees it.
pub(crate) struct Head {
    /// Its fields, with those of the whole container: also of what is of
    /// it outside the stretch.
    pub shown: ContainerHead,
    /// The whole container.
    pub bounds: Bounds,
    /// Its share of the stretch.
    pub extent: Bounds,
    /// Whether it is a container with a prefix of its own on each line.
    pub frame: bool,
    /// Whether a fence closes it.
    pub sealed: bool,
    /// The lines the stretch holds of it, when it is a fenced block.
    pub literal: Option<String>,
}

/// What takes the containers of a walk.
pub(crate) trait ScopeSink {
    /// What the sink keeps of a node.
    type Item;

    /// The complete node `rel` of a tile that starts at `base`.
    fn map_node(&mut self, rel: &Node, base: usize) -> Self::Item;

    /// A block identifier line after the node of `item` gives it the
    /// identifier `id`: the node then has `bounds`.
    fn name_node(&mut self, item: &mut Self::Item, id: &str, bounds: Bounds);

    /// The container `head` holds `items`: the nodes of its head first
    /// ([`ContainerOpener::head_nodes`]), then those of its content. What
    /// it is to the scope it is in goes to `out`.
    fn push_peer(&mut self, head: Head, items: Vec<Self::Item>, out: &mut Vec<Self::Item>);
}

/// The sink that makes the node of each container.
pub(crate) struct AstSink;

impl ScopeSink for AstSink {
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
        let heads = head
            .shown
            .opener
            .map_or(0, |opener| opener.head_nodes as usize)
            .min(items.len());
        let rest = items.split_off(heads);
        let kind = match head.shown.props {
            ContainerProps::Callout { variant, collapsed } => Kind::Callout {
                variant,
                collapsed,
                title: (!items.is_empty()).then_some(items),
                content: rest,
            },
            ContainerProps::List {
                flavor,
                start,
                delimiter,
                tight,
            } => Kind::List {
                flavor,
                start,
                delimiter,
                tight,
                items: rest,
            },
            ContainerProps::ListItem { status } => Kind::ListItem {
                status,
                content: rest,
            },
            ContainerProps::Table { columns } => Kind::Table {
                columns,
                head: items,
                content: rest,
            },
            ContainerProps::CodeBlock {
                info,
                language,
                fenced,
                closed,
            } => Kind::CodeBlock {
                info,
                language,
                literal: head.literal.unwrap_or_default(),
                fenced,
                closed,
            },
            ContainerProps::FormulaBlock => Kind::FormulaBlock {
                literal: head
                    .literal
                    .unwrap_or_default()
                    .trim_matches(BLOCK_WHITESPACE)
                    .to_string(),
            },
            ContainerProps::Footnote { label } => Kind::Footnote {
                label,
                content: rest,
            },
            ContainerProps::Directive { name } => Kind::DirectiveBlock {
                name,
                label: items.pop().map(Box::new),
                content: rest,
            },
            ContainerProps::DefinitionList => Kind::DefinitionList { definitions: rest },
            ContainerProps::Definition {
                compact,
                body_index: 0,
            } => Kind::Definition {
                term: items,
                bodies: vec![rest],
                compact,
            },
            ContainerProps::Definition { .. } => {
                // One more `: ` of the definition before it.
                if let Some(Kind::Definition { bodies, .. }) =
                    out.last_mut().map(|node| &mut node.kind)
                {
                    bodies.push(rest);
                }
                return;
            }
        };
        let mut node = Node::new(kind, head.bounds);
        node.anchor = head.shown.anchor;
        node.attributes = head.shown.attributes;
        out.push(node);
    }
}

/// A container that is open in the walk.
struct Frame<'a> {
    /// What opened it, and the start of the tile of that.
    open: Spot,
    base: usize,
    head: &'a OpenHead,
    /// Where its share of the stretch starts.
    from: usize,
    /// Whether it opened in the stretch.
    local: bool,
    /// Its place among the `: ` of its definition, when the walk knows.
    index: u32,
}

/// One `: ` of a definition, which waits for the end of its definition.
struct Held<I> {
    spot: Spot,
    index: u32,
    extent: Bounds,
    heads: Option<u32>,
    items: Vec<I>,
}

/// The definition whose `: ` pass by.
struct Def {
    start: usize,
    compact: bool,
    /// How many `: ` it has so far.
    count: u32,
}

/// Peers of one scope that fuse.
struct Run<'a, I> {
    /// The first of them in the stretch, and the start of its tile.
    spot: Spot,
    base: usize,
    item: &'a TileItem,
    /// The whole run, and the item after it, when the tiles told: its
    /// first peer may be before the stretch.
    whole: Option<(Whole<'a>, Spot)>,
    /// What its parts sum up to, when they are all in the stretch so far.
    fold: TileStats,
    /// The nodes right in the node it makes.
    items: Vec<I>,
    /// Its share of the stretch.
    extent: Option<Bounds>,
    /// The identifier that a block identifier line of the stretch gave it.
    anchor: Option<String>,
    /// The lines of it in the stretch, when it is a fenced block.
    literal: Option<String>,
    def: Option<Def>,
    held: Vec<Held<I>>,
}

impl<'a, I> Run<'a, I> {
    fn new(spot: Spot, base: usize, item: &'a TileItem, whole: Option<(Whole<'a>, Spot)>) -> Self {
        Self {
            spot,
            base,
            item,
            whole,
            fold: TileStats::default(),
            items: vec![],
            extent: None,
            anchor: None,
            literal: None,
            def: None,
            held: vec![],
        }
    }

    /// Widen its share of the stretch.
    fn stretch(&mut self, start: usize, end: usize) {
        let (start, end) = self.extent.map_or((start, end), |extent| {
            (extent.start.min(start), extent.end.max(end))
        });
        self.extent = Some(Bounds::new(start, end.max(start)));
    }
}

/// One scope that is open in the walk: the document, or the content of a
/// container.
struct Level<'a, I> {
    frame: Option<Frame<'a>>,
    /// The nodes right in it.
    items: Vec<I>,
    /// The peers at its end, which the next one may fuse with.
    run: Option<Run<'a, I>>,
    /// What its items in the stretch sum up to.
    total: TileStats,
    /// Whether a peer of it may be before the stretch, and none was in
    /// the stretch so far.
    lead: bool,
}

impl<'a, I> Level<'a, I> {
    fn new(frame: Option<Frame<'a>>, lead: bool) -> Self {
        Self {
            frame,
            items: vec![],
            run: None,
            total: TileStats::default(),
            lead,
        }
    }
}

fn narrow(count: usize) -> u32 {
    u32::try_from(count).unwrap_or(u32::MAX)
}

/// What `sink` keeps of `node` of a tile that starts at `base`, with
/// `cursor` moved past the node.
fn place<S: ScopeSink>(sink: &mut S, cursor: &mut usize, node: &Node, base: usize) -> S::Item {
    *cursor = (*cursor).max(base + node.span.end);
    sink.map_node(node, base)
}

fn opener(start: usize, heads: u32) -> ContainerOpener {
    ContainerOpener {
        bounds: Bounds::new(start, start),
        head_nodes: heads,
    }
}

/// The walk over the items of a stretch of tiles.
pub(crate) struct ScopeDriver<'a, 'b, S: ScopeSink> {
    reader: &'b Reader<'a>,
    sink: &'b mut S,
    /// The first tile of the stretch.
    first: usize,
    /// Where the stretch ends.
    stop: usize,
    levels: Vec<Level<'a, S::Item>>,
    /// Where the last item ended.
    cursor: usize,
}

impl<'a, 'b, S: ScopeSink> ScopeDriver<'a, 'b, S> {
    /// Walk the tiles `tiles`: the containers go to `sink`, and the
    /// metadata of the document, when the stretch holds it, and the nodes
    /// right in the document come back.
    pub(crate) fn run(
        reader: &'b Reader<'a>,
        tiles: Range<usize>,
        sink: &'b mut S,
    ) -> (Option<S::Item>, Vec<S::Item>) {
        let tree = reader.tree;
        let (start, entry) = tree
            .tile_at(tiles.start)
            .map_or((tree.total_bytes(), 0), |(start, rec)| {
                (start, rec.entry_state.containers.len())
            });
        let stop = tree
            .tile_at(tiles.end)
            .map_or(tree.total_bytes(), |(stop, _)| stop);
        let mut driver = Self {
            reader,
            sink,
            first: tiles.start,
            stop,
            levels: vec![Level::new(None, tiles.start > 0)],
            cursor: start,
        };
        for depth in 0..entry {
            if driver.resume(depth, start).is_none() {
                break;
            }
        }
        let mut metadata = None;
        let mut base = start;
        for (offset, rec) in tree.records(tiles.start).take(tiles.len()).enumerate() {
            let tile = tiles.start + offset;
            if tile == 0 {
                if let Some(node) = &rec.rel_metadata {
                    metadata = Some(place(driver.sink, &mut driver.cursor, node, base));
                }
            }
            let pieces = rec.pieces();
            for (index, (item, piece)) in rec.rel_items.iter().zip(pieces).enumerate() {
                let spot = Spot { tile, item: index };
                match item {
                    TileItem::ItemStep { .. } => driver.fold(piece),
                    TileItem::Open(head) => {
                        driver.peer(spot, base, item, piece);
                        driver.enter(spot, base, head);
                    }
                    TileItem::Node(node) => {
                        let starts = driver.peer(spot, base, item, piece);
                        driver.node(spot, base, node, starts);
                    }
                    TileItem::Close(tail) => driver.close(base, tail, piece),
                }
            }
            driver.fold(rec.tail());
            base += rec.tile_bytes;
        }
        (metadata, driver.finish())
    }

    /// Sum `piece` up in the innermost scope.
    fn fold(&mut self, piece: TileStats) {
        let Some(level) = self.levels.last_mut() else {
            return;
        };
        level.total = level.total.combine(piece);
        if let Some(run) = level.run.as_mut().filter(|run| run.whole.is_none()) {
            run.fold = run.fold.combine(piece);
        }
    }

    /// The container that is open at `depth` where the stretch starts.
    fn resume(&mut self, depth: usize, start: usize) -> Option<()> {
        let reader = self.reader;
        let open = reader.open_of(self.first, depth)?;
        let (base, item) = reader.item(open)?;
        let TileItem::Open(head) = item else {
            return None;
        };
        let whole = reader.peers(open, depth)?;
        let level = self.levels.last_mut()?;
        level.run = Some(Run::new(open, base, item, Some(whole)));
        level.lead = false;
        let frame = Frame {
            open,
            base,
            head,
            from: start,
            local: false,
            index: 0,
        };
        self.levels.push(Level::new(Some(frame), true));
        Some(())
    }

    /// The item at `spot`, which sums up to `piece`, is a peer of the
    /// innermost scope: it is of the run at the end of that scope when it
    /// fuses, and else starts one. Tells whether it is the first of its run.
    fn peer(&mut self, spot: Spot, base: usize, item: &'a TileItem, piece: TileStats) -> bool {
        let depth = self.levels.len() - 1;
        let fuses = self.levels[depth]
            .run
            .as_ref()
            .is_some_and(|run| match &run.whole {
                Some((_, until)) => spot < *until,
                None => run.fold.combine(piece).blocks_at(depth) == Some(1),
            });
        let mut starts = false;
        if fuses {
            if piece.scope.first == LeftBorder::DefTerm {
                // The definition before this one is whole.
                self.settle(depth, true);
            }
        } else {
            self.flush(depth, true);
            let level = &mut self.levels[depth];
            let whole = if level.lead && piece.scope.first.can_fuse() {
                self.reader.peers(spot, depth)
            } else {
                None
            };
            starts = whole.as_ref().is_none_or(|(whole, _)| whole.first == spot);
            level.run = Some(Run::new(spot, base, item, whole));
        }
        self.levels[depth].lead = false;
        self.fold(piece);
        starts
    }

    /// A container opens at `spot`.
    fn enter(&mut self, spot: Spot, base: usize, head: &'a OpenHead) {
        let depth = self.levels.len() - 1;
        let from = match head {
            OpenHead::Callout { rel_start, .. }
            | OpenHead::ListItem { rel_start, .. }
            | OpenHead::Directive { rel_start, .. }
            | OpenHead::Footnote { rel_start, .. }
            | OpenHead::Definition { rel_start, .. } => base + rel_start,
            // One more `: ` starts where the one before it ended.
            OpenHead::PeerDefBody { .. } => self.cursor,
        };
        let mut index = 0;
        if let Some(run) = self.levels[depth].run.as_mut() {
            match head {
                OpenHead::Definition {
                    rel_start, compact, ..
                } => {
                    run.def = Some(Def {
                        start: base + rel_start,
                        compact: *compact,
                        count: 1,
                    });
                }
                OpenHead::PeerDefBody { .. } => {
                    if let Some(def) = &mut run.def {
                        index = def.count;
                        def.count += 1;
                    }
                }
                _ => {}
            }
        }
        let frame = Frame {
            open: spot,
            base,
            head,
            from,
            local: true,
            index,
        };
        let mut level = Level::new(Some(frame), false);
        let heads: &[Node] = match head {
            OpenHead::Callout { rel_title, .. } => rel_title.as_deref().unwrap_or_default(),
            OpenHead::Directive { rel_label, .. } => {
                rel_label.as_deref().map_or(&[], core::slice::from_ref)
            }
            OpenHead::Definition { rel_term, .. } => rel_term,
            _ => &[],
        };
        for node in heads {
            level
                .items
                .push(place(self.sink, &mut self.cursor, node, base));
        }
        self.levels.push(level);
    }

    /// A complete item of the innermost scope: `starts` tells whether it
    /// is the first of its run.
    #[allow(clippy::too_many_lines)]
    fn node(&mut self, spot: Spot, base: usize, node: &TileNode, starts: bool) {
        let Self {
            levels,
            cursor,
            sink,
            ..
        } = self;
        let Some(run) = levels.last_mut().and_then(|level| level.run.as_mut()) else {
            return;
        };
        match node {
            TileNode::Block(node) => run.items.push(place(*sink, cursor, node, base)),
            TileNode::ListItem { node, .. } | TileNode::TableRow { node } => {
                run.stretch(base + node.span.start, base + node.span.end);
                run.items.push(place(*sink, cursor, node, base));
            }
            TileNode::Definition(node) => {
                let Kind::Definition {
                    term,
                    bodies,
                    compact,
                } = &node.kind
                else {
                    return;
                };
                let (start, end) = (base + node.span.start, base + node.span.end);
                run.def = Some(Def {
                    start,
                    compact: *compact,
                    count: 1,
                });
                let mut items = Vec::with_capacity(term.len());
                for node in term.iter().chain(bodies.iter().flatten()) {
                    items.push(place(*sink, cursor, node, base));
                }
                *cursor = (*cursor).max(end);
                run.stretch(start, end);
                run.held.push(Held {
                    spot,
                    index: 0,
                    extent: Bounds::new(start, end.max(start)),
                    heads: Some(narrow(term.len())),
                    items,
                });
            }
            TileNode::PeerDefBody {
                rel_end, content, ..
            } => {
                let mut index = 0;
                if let Some(def) = &mut run.def {
                    index = def.count;
                    def.count += 1;
                }
                // One more `: ` starts where the one before it ended.
                let from = *cursor;
                let end = base + content.last().map_or(*rel_end, Node::end).max(*rel_end);
                let mut items = Vec::with_capacity(content.len());
                for node in content {
                    items.push(place(*sink, cursor, node, base));
                }
                *cursor = (*cursor).max(end);
                run.stretch(from, end);
                run.held.push(Held {
                    spot,
                    index,
                    extent: Bounds::new(from, end.max(from)),
                    heads: None,
                    items,
                });
            }
            TileNode::TableStart {
                rel_span,
                head,
                rows,
                ..
            } => {
                let end = rows
                    .last()
                    .map_or(rel_span.end, Node::end)
                    .max(rel_span.end);
                for node in head.iter().chain(rows) {
                    run.items.push(place(*sink, cursor, node, base));
                }
                *cursor = (*cursor).max(base + end);
                run.stretch(base + rel_span.start, base + end);
            }
            TileNode::CodeFencedStart {
                rel_span, literal, ..
            } => {
                run.literal = Some(literal.clone());
                *cursor = (*cursor).max(base + rel_span.end);
                run.stretch(base + rel_span.start, base + rel_span.end);
            }
            TileNode::CodeFencedPiece {
                rel_end, literal, ..
            } => {
                // The lines start where the ones before them ended.
                let start = run.extent.map_or(*cursor, |extent| extent.start);
                let end = rel_end.map_or(*cursor, |end| base + end).max(start);
                run.literal
                    .get_or_insert_with(String::new)
                    .push_str(literal);
                *cursor = (*cursor).max(end);
                run.stretch(start, end);
            }
            TileNode::AnchorLine {
                rel_id_span,
                rel_line_span,
                id,
                ..
            } => {
                let name = Bounds::new(base + rel_id_span.start, base + rel_id_span.end);
                if starts {
                    // It gives its identifier to no peer: it is text.
                    let text = Node::new(
                        Kind::Text {
                            literal: format!("#{id}#"),
                        },
                        name,
                    );
                    let line = Bounds::new(base + rel_line_span.start, base + rel_line_span.end);
                    let node = Node::new(
                        Kind::Paragraph {
                            content: vec![text],
                        },
                        line,
                    );
                    run.items.push(place(*sink, cursor, &node, 0));
                } else {
                    run.anchor = Some(id.clone());
                    *cursor = (*cursor).max(name.end);
                    run.stretch(name.start, name.end);
                }
            }
        }
    }

    /// The innermost container closes with `tail`, in a tile that starts
    /// at `base`: `piece` sums `tail` up.
    fn close(&mut self, base: usize, tail: &CloseTail, piece: TileStats) {
        if self.levels.len() < 2 {
            return;
        }
        self.flush(self.levels.len() - 1, true);
        let Some(level) = self.levels.pop() else {
            return;
        };
        let end = base
            + match tail {
                CloseTail::Callout { rel_end }
                | CloseTail::Directive { rel_end, .. }
                | CloseTail::Footnote { rel_end }
                | CloseTail::DefBody { rel_end } => *rel_end,
                CloseTail::ListItem { rel_item_end, .. } => *rel_item_end,
            };
        let total = level.total.combine(piece);
        self.cursor = self.cursor.max(end);
        self.leave(level, Some(end));
        self.fold(total);
    }

    /// The container of `level` is whole as far as the stretch goes: it
    /// ended at `end`, or is open where the stretch ends. It is a part of
    /// the run at the end of the scope it is in.
    fn leave(&mut self, level: Level<'a, S::Item>, end: Option<usize>) {
        let reader = self.reader;
        let Some(frame) = level.frame else {
            return;
        };
        let depth = self.levels.len() - 1;
        let stop = end.map_or(self.stop, |_| self.cursor);
        let extent = Bounds::new(frame.from, stop.max(frame.from));
        let Some(run) = self.levels[depth].run.as_mut() else {
            return;
        };
        run.stretch(extent.start, extent.end);
        match frame.head {
            OpenHead::Callout { .. } | OpenHead::Directive { .. } | OpenHead::Footnote { .. } => {
                // The run is this container.
                let mut items = level.items;
                run.items.append(&mut items);
            }
            OpenHead::ListItem {
                rel_start,
                status,
                anchor,
                ..
            } => {
                let start = frame.base + rel_start;
                // The item ends before the blank lines that its list has
                // after it.
                let end = end.unwrap_or_else(|| reader.item_end(frame.open, depth));
                let head = Head {
                    shown: ContainerHead {
                        props: ContainerProps::ListItem { status: *status },
                        anchor: anchor.clone(),
                        attributes: Attributes::default(),
                        opener: frame.local.then(|| opener(start, 0)),
                    },
                    bounds: Bounds::new(start, end.max(start)),
                    extent,
                    frame: true,
                    sealed: false,
                    literal: None,
                };
                self.sink.push_peer(head, level.items, &mut run.items);
            }
            OpenHead::Definition { rel_term, .. } => run.held.push(Held {
                spot: frame.open,
                index: frame.index,
                extent,
                heads: frame.local.then(|| narrow(rel_term.len())),
                items: level.items,
            }),
            OpenHead::PeerDefBody { .. } => run.held.push(Held {
                spot: frame.open,
                index: frame.index,
                extent,
                heads: None,
                items: level.items,
            }),
        }
    }

    /// Hand over each `: ` that waits in the run at the end of the scope
    /// at `depth`: its definition is whole, in the stretch when `ended`.
    fn settle(&mut self, depth: usize, ended: bool) {
        let reader = self.reader;
        let Some(run) = self.levels[depth].run.as_mut() else {
            return;
        };
        let local = ended && run.whole.is_none();
        let end = run.fold.scope_at(depth).and_then(|scope| scope.end);
        for held in core::mem::take(&mut run.held) {
            let info = match &run.def {
                Some(def) if local => Some(DefInfo {
                    bounds: Bounds::new(
                        def.start,
                        end.map_or(def.start, |end| run.base + end).max(def.start),
                    ),
                    compact: def.compact,
                    index: held.index,
                }),
                _ => reader.definition_of(held.spot, depth),
            };
            let Some(info) = info else {
                continue;
            };
            let head = Head {
                shown: ContainerHead {
                    props: ContainerProps::Definition {
                        compact: info.compact,
                        body_index: info.index,
                    },
                    anchor: None,
                    attributes: Attributes::default(),
                    opener: held.heads.map(|heads| opener(info.bounds.start, heads)),
                },
                bounds: info.bounds,
                extent: held.extent,
                frame: true,
                sealed: false,
                literal: None,
            };
            self.sink.push_peer(head, held.items, &mut run.items);
        }
        run.def = None;
    }

    /// The run at the end of the scope at `depth` takes no more peers of
    /// the stretch: its node, or its container, goes to the scope. When
    /// `ended`, it takes no more peers at all.
    #[allow(clippy::too_many_lines)]
    fn flush(&mut self, depth: usize, ended: bool) {
        self.settle(depth, ended);
        let Some(mut run) = self.levels[depth].run.take() else {
            return;
        };
        let whole = match run.whole.take() {
            Some((whole, _)) => Some(whole),
            None if ended => run.fold.scope_at(depth).and_then(|scope| {
                let start = run.base + run.item.start()?;
                let end = scope.end.map_or(start, |end| run.base + end);
                Some(Whole {
                    first: run.spot,
                    item: run.item,
                    bounds: Bounds::new(start, end.max(start)),
                    scope: *scope,
                    open: false,
                    anchor: run.anchor.take(),
                })
            }),
            None => self.reader.peers(run.spot, depth).map(|(whole, _)| whole),
        };
        let Some(whole) = whole else {
            return;
        };
        let out = &mut self.levels[depth].items;
        let local = whole.first.tile >= self.first;
        let start = whole.bounds.start;
        let scope = whole.scope;
        let (props, anchor, attributes, frame, heads) = match whole.item {
            TileItem::Node(TileNode::Block(_)) if local => {
                // A complete node: a block identifier line after it gives
                // it its identifier.
                for mut item in run.items {
                    if let Some(id) = whole.anchor.as_deref().filter(|_| scope.anchored) {
                        self.sink.name_node(&mut item, id, whole.bounds);
                    }
                    out.push(item);
                }
                return;
            }
            TileItem::Node(TileNode::AnchorLine { .. }) => {
                out.append(&mut run.items);
                return;
            }
            TileItem::Node(TileNode::Block(node)) => {
                // The node is in a tile before the stretch, which holds
                // the block identifier line after it.
                let props = match &node.kind {
                    Kind::Callout {
                        variant, collapsed, ..
                    } => ContainerProps::Callout {
                        variant: variant.clone(),
                        collapsed: *collapsed,
                    },
                    Kind::List {
                        flavor,
                        start,
                        delimiter,
                        tight,
                        ..
                    } => ContainerProps::List {
                        flavor: *flavor,
                        start: *start,
                        delimiter: *delimiter,
                        tight: *tight,
                    },
                    Kind::Table { columns, .. } => ContainerProps::Table {
                        columns: columns.clone(),
                    },
                    _ => return,
                };
                (props, whole.anchor, node.attributes.clone(), false, 0)
            }
            TileItem::Open(OpenHead::Callout {
                variant,
                collapsed,
                rel_title,
                anchor,
                attributes,
                ..
            }) => (
                ContainerProps::Callout {
                    variant: variant.clone(),
                    collapsed: *collapsed,
                },
                anchor.clone().or(whole.anchor),
                attributes.clone(),
                true,
                rel_title.as_ref().map_or(0, Vec::len),
            ),
            TileItem::Open(OpenHead::Directive {
                name,
                rel_label,
                anchor,
                attributes,
                ..
            }) => (
                ContainerProps::Directive { name: name.clone() },
                anchor.clone(),
                attributes.clone(),
                true,
                usize::from(rel_label.is_some()),
            ),
            TileItem::Open(OpenHead::Footnote { label, .. }) => (
                ContainerProps::Footnote {
                    label: label.clone(),
                },
                None,
                Attributes::default(),
                true,
                0,
            ),
            TileItem::Open(OpenHead::ListItem {
                flavor,
                start_value,
                delimiter,
                ..
            })
            | TileItem::Node(TileNode::ListItem {
                flavor,
                start_value,
                delimiter,
                ..
            }) => (
                ContainerProps::List {
                    flavor: *flavor,
                    start: *start_value,
                    delimiter: *delimiter,
                    tight: !(scope.loose || whole.open && scope.tail_body.loose),
                },
                whole.anchor,
                Attributes::default(),
                false,
                0,
            ),
            TileItem::Open(OpenHead::Definition { .. } | OpenHead::PeerDefBody { .. })
            | TileItem::Node(TileNode::Definition(_) | TileNode::PeerDefBody { .. }) => (
                ContainerProps::DefinitionList,
                None,
                Attributes::default(),
                false,
                0,
            ),
            TileItem::Node(TileNode::TableStart { columns, head, .. }) => (
                ContainerProps::Table {
                    columns: columns.clone(),
                },
                whole.anchor,
                Attributes::default(),
                false,
                head.len(),
            ),
            TileItem::Node(TileNode::TableRow { node }) => {
                // A row with no table before it is a table of its own.
                let cells = match &node.kind {
                    Kind::TableRow { cells } => cells.len(),
                    _ => 0,
                };
                (
                    ContainerProps::Table {
                        columns: vec![Flow::None; cells],
                    },
                    whole.anchor,
                    Attributes::default(),
                    false,
                    0,
                )
            }
            TileItem::Node(TileNode::CodeFencedStart {
                info,
                language,
                is_formula,
                anchor,
                attributes,
                ..
            }) => {
                if *is_formula {
                    (
                        ContainerProps::FormulaBlock,
                        None,
                        Attributes::default(),
                        false,
                        0,
                    )
                } else {
                    (
                        ContainerProps::CodeBlock {
                            info: info.clone(),
                            language: language.clone(),
                            fenced: true,
                            closed: scope.sealed,
                        },
                        anchor.clone(),
                        attributes.clone(),
                        false,
                        0,
                    )
                }
            }
            TileItem::Node(TileNode::CodeFencedPiece { .. })
            | TileItem::ItemStep { .. }
            | TileItem::Close(_) => return,
        };
        let head = Head {
            shown: ContainerHead {
                props,
                anchor,
                attributes,
                opener: local.then(|| opener(start, narrow(heads))),
            },
            bounds: whole.bounds,
            extent: run.extent.unwrap_or(Bounds::new(self.cursor, self.cursor)),
            frame,
            sealed: scope.sealed,
            literal: run.literal,
        };
        self.sink.push_peer(head, run.items, out);
    }

    /// The stretch ended: each scope that is open, innermost first, has
    /// its run and its container handed over as far as they go. The nodes
    /// right in the document come back.
    fn finish(mut self) -> Vec<S::Item> {
        let mut open = false;
        loop {
            let depth = self.levels.len() - 1;
            // A run goes on past the stretch in the container that is
            // open at its end, or with a peer that fuses with its last.
            let more = open
                || self.levels[depth].run.as_ref().is_some_and(|run| {
                    run.fold
                        .scope_at(depth)
                        .is_some_and(|scope| scope.last.can_fuse())
                });
            self.flush(depth, !more);
            let Some(level) = self.levels.pop() else {
                return vec![];
            };
            if self.levels.is_empty() {
                return level.items;
            }
            self.leave(level, None);
            open = true;
        }
    }
}
