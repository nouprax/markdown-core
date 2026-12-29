//! Read-only projections from one [`Snapshot`][crate::session::Snapshot]: AST, tokens,
//! per-tile/sub-part nodes, delimiter partners, table cell columns, and unresolved references (`L5`).
//!
//! Nothing here is stored or cached. Every function is a pure projection over
//! [`TextStore`], [`TileTree`], [`RelationIndex`], and [`PhaseTable`], leaving
//! all transaction counters untouched and never importing [`crate::session::driver`].

use crate::ast::{Attributes, Bounds, Flow, Kind, Node};
use crate::contract::{ElemState, Phase, RecTag, RuleId, TapeAux, TapeRec, EXIT_FOLDED, NONE_LINK};
pub use crate::contract::{MarkRole, MarkState};
use crate::kernel::inline::{BareMark, BareSpan};
use crate::kernel::probe::{
    attach_attrs_to_node, BlockPeerKind, BlockSidecar, BuiltChild, ElemRole, InlineNodeAction,
    WalkLeaf, WindowTapeAccess, EXIT_BEFORE_PIECE, LONE_DELIM_LEAF, SPLIT_CONT_LEAF,
};
use crate::kernel::table::PhaseTable;
use crate::kernel::walk::{
    assemble_block_sequence, assemble_inline_slice, clamp_last_spine, shell_lower_view,
    shell_lower_view_mode, SeedFrame, TapeWalker,
};
use crate::session::index::RelationIndex;
use crate::session::scope::{Bares, Bytes, ContainerOpener, NodeHead};
use crate::session::tree::{resolve_anchor_in_tree, ScopeWindowInfo, TileTree};
use crate::session::UnresolvedReference;
pub use crate::text::SourceText;
use crate::text::{HoleSlice, TextStore};
use crate::util::parts::strip_line_end;
use core::ops::Range;
use std::collections::BTreeMap;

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
    /// The tile (or sub-part read), in absolute UTF-8 bytes.
    pub bounds: Bounds,
    /// The nodes that reach past what was read: the containers that hold
    /// nodes of this tile and reach past it or that this tile is a share
    /// of, and after them each node of the tile that a part of it is
    /// inside. Each one is in the one before it, outermost first.
    pub path: Vec<NodeHead>,
    /// The complete nodes of this tile, in source order, with absolute
    /// spans: for each container of `path` that starts here, the nodes of
    /// its head ([`ContainerOpener::head_nodes`]), and then the nodes in
    /// the last container of `path`, or in the document when `path` is
    /// empty.
    pub nodes: Vec<Node>,
    /// The share this tile holds of a fenced or verbatim block.
    pub piece: Option<LeafPiece>,
}

/// The lines one tile holds of a fenced code, formula, HTML, comment, or frontmatter block.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LeafPiece {
    /// Those lines, in absolute UTF-8 bytes.
    pub bounds: Bounds,
    /// Those lines without container prefixes and fence indentation.
    pub literal: String,
}

/// Internal per-container descriptor built during [`Reader::plan`].
#[allow(clippy::struct_excessive_bools)]
#[derive(Clone, Debug)]
pub(crate) struct PlanHead {
    pub shown: NodeHead,
    pub bounds: Bounds,
    pub extent: Bounds,
    pub rule: Option<RuleId>,
    pub is_frame: bool,
    pub is_fenced: bool,
}

/// Lowered plan of a contiguous piece window inside a tile.
#[derive(Clone, Debug)]
pub(crate) struct Plan {
    pub bounds: Bounds,
    pub heads: Vec<PlanHead>,
    pub nodes: Vec<Node>,
    pub piece: Option<LeafPiece>,
}

impl Plan {
    #[must_use]
    pub(crate) fn into_nodes(self) -> TileNodes {
        TileNodes {
            bounds: self.bounds,
            path: self.heads.into_iter().map(|h| h.shown).collect(),
            nodes: self.nodes,
            piece: self.piece,
        }
    }
}

/// Read-only projection handle over a committed snapshot (`L5`).
#[derive(Clone, Copy)]
pub(crate) struct Reader<'a> {
    tree: &'a TileTree,
    text: &'a TextStore,
    relations: &'a RelationIndex,
    table: &'a PhaseTable,
    doc_span_end: usize,
}

fn narrow(index: usize) -> u16 {
    u16::try_from(index).unwrap_or(u16::MAX)
}

fn narrow_wide(index: usize) -> u32 {
    u32::try_from(index).unwrap_or(u32::MAX)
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

impl WindowTapeAccess for Reader<'_> {
    fn piece_index_at(&self, byte_offset: usize) -> Option<usize> {
        self.tree.piece_at_byte(byte_offset).map(|(idx, _, _)| idx)
    }

    fn piece_tape_at(&self, piece_idx: usize) -> Option<(Bounds, &[TapeRec], &TapeAux)> {
        let (start, rec) = self.tree.piece_at(piece_idx)?;
        Some((
            Bounds::new(start, start + rec.piece_bytes()),
            &rec.tape,
            &rec.aux,
        ))
    }

    fn next_active_piece(
        &self,
        from_piece: usize,
        limit_piece: usize,
        stop_mask: crate::kernel::probe::ByteMask,
    ) -> usize {
        self.tree
            .next_active_inline_piece(from_piece..limit_piece, stop_mask)
    }
}

/// Intra-tile piece window, optionally narrowed to one `O(1)`-sized sub-piece span inside a
/// [`FoldedVeilSubtree`][crate::session::tree::FoldedVeilSubtree].
#[derive(Clone, Debug)]
pub(crate) struct PartSlice {
    pub pieces: Range<usize>,
    pub sub_bounds: Option<Bounds>,
}

impl<'a> Reader<'a> {
    #[must_use]
    pub(crate) fn new(
        tree: &'a TileTree,
        text: &'a TextStore,
        relations: &'a RelationIndex,
        table: &'a PhaseTable,
        doc_span_end: usize,
    ) -> Self {
        Self {
            tree,
            text,
            relations,
            table,
            doc_span_end,
        }
    }

    /// Materializes the canonical `Kind::Document` AST in `O(n)` via [`TapeWalker::lower_document`].
    #[must_use]
    pub(crate) fn materialize_ast(&self) -> Node {
        let all_pieces = self.tree.iter_pieces();
        let mut refs: Vec<(Bounds, &[TapeRec], &TapeAux)> = Vec::with_capacity(all_pieces.len());
        for (start, rec) in &all_pieces {
            let end = *start + rec.piece_bytes();
            refs.push((Bounds::new(*start, end), &rec.tape, &rec.aux));
        }
        let (mut root, _) = TapeWalker::lower_document(self.text, self.table, &refs);
        root.span = Bounds::new(0, self.doc_span_end);
        root
    }

    /// Returns the piece index span `start..end` of `tile` in `O(log B)`.
    #[must_use]
    pub(crate) fn pieces(&self, tile: usize) -> Option<Range<usize>> {
        self.tree.tile_pieces(tile)
    }

    /// Returns the minimal intra-line-cut piece stretch inside `tile` covering `bounds` in `O(log B)`.
    #[must_use]
    pub(crate) fn pieces_in(&self, tile: usize, bounds: Bounds) -> Option<Range<usize>> {
        let tile_pieces = self.tree.tile_pieces(tile)?;
        let (t_start, _) = self.tree.piece_at(tile_pieces.start)?;
        let (last_s, last_rec) = self.tree.piece_at(tile_pieces.end - 1)?;
        let t_end = last_s + last_rec.piece_bytes();
        if bounds.start > bounds.end || bounds.start < t_start || bounds.end > t_end {
            return None;
        }
        if bounds == Bounds::new(t_start, t_end) || tile_pieces.len() == 1 {
            return Some(tile_pieces);
        }

        let p_lo = if bounds.start == t_end {
            tile_pieces.end - 1
        } else {
            let (idx, _, _) = self.tree.piece_at_byte(bounds.start)?;
            idx.clamp(tile_pieces.start, tile_pieces.end - 1)
        };
        let p_hi = if bounds.end <= bounds.start {
            p_lo + 1
        } else {
            let (idx, _, _) = self.tree.piece_at_byte(bounds.end - 1)?;
            (idx + 1).clamp(p_lo + 1, tile_pieces.end)
        };

        Some(self.tree.snap_split_delim_pieces(&tile_pieces, p_lo, p_hi))
    }

    fn folded_sub_bounds(
        p_start: usize,
        rec: &crate::session::tree::PieceRecord,
        bounds: Bounds,
    ) -> Option<Bounds> {
        let p_len = rec.piece_bytes();
        let one_plain_leaf = rec.tape.len() == 1
            && rec.tape[0].link == NONE_LINK
            && matches!(rec.tape[0].tag, RecTag::CONTENT | RecTag::LITERAL);
        if !one_plain_leaf || p_len == 0 {
            return None;
        }
        let fv = rec.folded_veil.as_ref()?;
        let sub_cnt = fv.subtree.count();
        if sub_cnt <= 1 {
            return None;
        }
        let rel_s = bounds.start.saturating_sub(p_start).min(p_len);
        let sub_lo = if rel_s >= p_len {
            sub_cnt - 1
        } else {
            fv.subtree
                .seek::<Bytes>(|b| b.0 > rel_s)
                .map_or(sub_cnt - 1, |found| found.index.min(sub_cnt - 1))
        };
        let sub_hi = if bounds.end <= bounds.start || bounds.end <= p_start {
            (sub_lo + 1).min(sub_cnt)
        } else if bounds.end >= p_start + p_len {
            sub_cnt
        } else {
            let rel_e = (bounds.end - 1)
                .saturating_sub(p_start)
                .min(p_len.saturating_sub(1));
            let end_i = fv
                .subtree
                .seek::<Bytes>(|b| b.0 > rel_e)
                .map_or(sub_cnt - 1, |found| found.index);
            (end_i + 1).clamp(sub_lo + 1, sub_cnt)
        };
        let lo_place = fv.subtree.place::<Bytes>(sub_lo)?;
        let hi_place = fv.subtree.place::<Bytes>(sub_hi - 1)?;
        let sub_s = lo_place.before.0;
        let sub_e = hi_place.before.0 + hi_place.item.piece_bytes();
        (sub_s < sub_e).then_some(Bounds::new(p_start + sub_s, p_start + sub_e))
    }

    /// Returns the [`PartSlice`] inside `tile` covering `bounds`, descending into a
    /// [`FoldedVeilSubtree`][crate::session::tree::FoldedVeilSubtree] in `O(log K)` at either
    /// endpoint when `bounds` selects a sub-span of a folded veiled piece.
    #[must_use]
    pub(crate) fn part_in(&self, tile: usize, bounds: Bounds) -> Option<PartSlice> {
        let pieces = self.pieces_in(tile, bounds)?;
        let (first_start, first_rec) = self.tree.piece_at(pieces.start)?;
        let (last_start, last_rec) = self.tree.piece_at(pieces.end - 1)?;
        let raw_start = first_start;
        let raw_end = last_start + last_rec.piece_bytes();
        let (win_start, win_end) = if pieces.len() == 1 {
            if bounds.start <= raw_start && bounds.end >= raw_end {
                (raw_start, raw_end)
            } else if let Some(sb) = Self::folded_sub_bounds(first_start, first_rec, bounds) {
                (sb.start, sb.end)
            } else {
                (raw_start, raw_end)
            }
        } else {
            let first_end = first_start + first_rec.piece_bytes();
            let ws = if bounds.start > first_start && bounds.start < first_end {
                Self::folded_sub_bounds(
                    first_start,
                    first_rec,
                    Bounds::new(bounds.start, first_end),
                )
                .map_or(raw_start, |sb| sb.start)
            } else {
                raw_start
            };
            let we = if bounds.end > last_start && bounds.end < raw_end {
                Self::folded_sub_bounds(last_start, last_rec, Bounds::new(last_start, bounds.end))
                    .map_or(raw_end, |sb| sb.end)
            } else {
                raw_end
            };
            (ws, we)
        };
        let sub_bounds = (win_start < win_end && (win_start > raw_start || win_end < raw_end))
            .then_some(Bounds::new(win_start, win_end));
        Some(PartSlice { pieces, sub_bounds })
    }

    /// Returns the exact [`Bounds`] of the part inside `tile` covering `bounds` in `O(log B)`.
    #[must_use]
    pub(crate) fn part_bounds_in(&self, tile: usize, bounds: Bounds) -> Option<Bounds> {
        let part = self.part_in(tile, bounds)?;
        if let Some(sub) = part.sub_bounds {
            return Some(sub);
        }
        let (raw_win_start, _) = self.tree.piece_at(part.pieces.start)?;
        let (last_start, last_rec) = self.tree.piece_at(part.pieces.end - 1)?;
        Some(Bounds::new(
            raw_win_start,
            last_start + last_rec.piece_bytes(),
        ))
    }

    /// Returns absolute [`Bounds`] of container `depth` in `TileNodes::path` of `tile` in `O(log B + piece)`.
    #[must_use]
    pub(crate) fn container(&self, tile: usize, depth: usize) -> Option<Bounds> {
        let pieces = self.pieces(tile)?;
        let (t_start, _) = self.tree.piece_at(pieces.start)?;
        let (last_s, last_rec) = self.tree.piece_at(pieces.end - 1)?;
        let tile_bounds = Bounds::new(t_start, last_s + last_rec.piece_bytes());
        let first_plan = self.plan_part(
            PartSlice {
                pieces: pieces.start..pieces.start + 1,
                sub_bounds: None,
            },
            true,
        )?;
        let clipped_mid_tile = first_plan.bounds.end < tile_bounds.end;
        let tail_open_rule = if clipped_mid_tile {
            last_rec.exit_state().tape_leaf().and_then(|(st, _)| {
                let closed_before_next = last_rec.exit_state().ends_line()
                    && self.tree.piece_item(pieces.end).is_some_and(|next_rec| {
                        next_rec
                            .tape
                            .iter()
                            .take_while(|r| {
                                r.tag == RecTag::EXIT && (r.flag & EXIT_BEFORE_PIECE) != 0
                            })
                            .any(|r| {
                                self.table
                                    .spec_of(RuleId(r.rule_or_depth))
                                    .is_none_or(|s| s.phase != Phase::Container)
                            })
                    });
                (!closed_before_next).then_some(st.rule)
            })
        } else {
            None
        };
        first_plan
            .heads
            .into_iter()
            .filter(|h| {
                let open_past_tile = tail_open_rule.is_some() && h.rule == tail_open_rule;
                !clipped_mid_tile
                    || open_past_tile
                    || h.is_frame
                    || matches!(h.shown.shell.kind, Kind::List { .. } | Kind::Table { .. })
                    || h.bounds.start < tile_bounds.start
                    || h.bounds.end > tile_bounds.end
            })
            .nth(depth)
            .map(|h| h.bounds)
    }

    /// Resolves `(ElemState, &'a TapeAux, usize)` of an `ENTER` matching `rule` at container depth
    /// `aim_depth` inside `opener_piece`.
    fn find_opener_enter(
        &self,
        opener_piece: usize,
        rule: RuleId,
        aim_depth: usize,
    ) -> Option<(ElemState, &'a TapeAux, usize)> {
        let (p_start, rec) = self.tree.piece_at(opener_piece)?;
        let mut cur_d = rec.entry_state().container_depth();
        for trec in &rec.tape {
            if trec.tag == RecTag::ENTER {
                let st = rec
                    .aux
                    .states
                    .get(trec.link as usize)
                    .copied()
                    .unwrap_or(ElemState {
                        rule: RuleId(trec.rule_or_depth),
                        ..ElemState::default()
                    });
                let is_cont = self
                    .table
                    .spec_of(st.rule)
                    .is_some_and(|s| s.phase == Phase::Container);
                let at_d = cur_d;
                if is_cont {
                    cur_d += 1;
                }
                if st.rule == rule && at_d == aim_depth {
                    return Some((st, &rec.aux, p_start + trec.rel_start as usize));
                }
            } else if trec.tag == RecTag::EXIT {
                let r = RuleId(trec.rule_or_depth);
                if self
                    .table
                    .spec_of(r)
                    .is_some_and(|s| s.phase == Phase::Container)
                {
                    cur_d = cur_d.saturating_sub(1);
                }
            }
        }
        Some((
            ElemState {
                rule,
                ..ElemState::default()
            },
            &rec.aux,
            p_start,
        ))
    }

    /// Resolves any `#id#` block anchor string attached at the tail piece of `scope_info`.
    fn resolve_attached_anchor(&self, scope_info: &ScopeWindowInfo) -> Option<String> {
        resolve_anchor_in_tree(self.tree, self.table, scope_info)
    }

    fn eval_tape_attr_sidecar(
        &self,
        p_start: usize,
        rec: &crate::session::tree::PieceRecord,
        enter_idx: usize,
    ) -> Option<(Option<String>, Attributes)> {
        let trec = rec.tape.get(enter_idx)?;
        let st = rec
            .aux
            .states
            .get(trec.link as usize)
            .copied()
            .unwrap_or(ElemState {
                rule: RuleId(trec.rule_or_depth),
                ..ElemState::default()
            });
        let spec = self.table.spec_of(st.rule)?;
        let role = spec.semantic.role;
        if role != ElemRole::BlockSidecar && !(role == ElemRole::InlineSidecar && st.flag != 0) {
            return None;
        }
        let mut inner_leaves = Vec::new();
        let mut sub_d = 0usize;
        let mut scan_idx = enter_idx + 1;
        let mut end_rel = trec.rel_end as usize;
        while let Some(sr) = rec.tape.get(scan_idx) {
            if sr.tag == RecTag::ENTER {
                sub_d += 1;
            } else if sr.tag == RecTag::EXIT {
                if sub_d == 0 {
                    end_rel = end_rel.max(sr.rel_end as usize);
                    break;
                }
                sub_d -= 1;
            } else if sub_d == 0 && sr.tag != RecTag::HOST {
                let l_txt = (sr.link != NONE_LINK && sr.tag.as_delimiter().is_none())
                    .then(|| rec.aux.texts.get(sr.link as usize).cloned())
                    .flatten();
                inner_leaves.push(WalkLeaf {
                    bounds: Bounds::new(
                        p_start + sr.rel_start as usize,
                        p_start + sr.rel_end as usize,
                    ),
                    tag: sr.tag,
                    flag: sr.flag,
                    rule_or_depth: sr.rule_or_depth,
                    text: l_txt,
                });
            }
            scan_idx += 1;
        }
        let s = p_start + trec.rel_start as usize;
        let e = (p_start + end_rel).max(s);
        let view = shell_lower_view(
            self.text,
            self.table,
            &rec.aux,
            (Bounds::new(s, e), Bounds::new(s, e)),
            &inner_leaves,
            HoleSlice::NONE,
        );
        if role == ElemRole::BlockSidecar {
            let lb = spec.semantic.lower_block?;
            return match lb(&view, st, Vec::new(), None, Attributes::default()).sidecar {
                Some(BlockSidecar::Attrs { anchor, attrs }) => Some((anchor, attrs)),
                _ => None,
            };
        }
        let li = spec.semantic.lower_inline?;
        match li(&view, st, Vec::new(), None, Attributes::default()) {
            InlineNodeAction::InlineAttrs { anchor, attrs, .. } => Some((anchor, attrs)),
            _ => None,
        }
    }

    fn eval_tape_sidecar(
        &self,
        p_start: usize,
        rec: &crate::session::tree::PieceRecord,
        enter_idx: usize,
    ) -> Option<BlockSidecar> {
        let trec = rec.tape.get(enter_idx)?;
        let st = rec
            .aux
            .states
            .get(trec.link as usize)
            .copied()
            .unwrap_or(ElemState {
                rule: RuleId(trec.rule_or_depth),
                ..ElemState::default()
            });
        let spec = self.table.spec_of(st.rule)?;
        let role = spec.semantic.role;
        let is_anchor_sidecar = role == ElemRole::Block
            && spec
                .block
                .is_some_and(|b| matches!((b.peer_kind)(st), BlockPeerKind::AnchorLine { .. }));
        if role != ElemRole::BlockSidecar
            && !is_anchor_sidecar
            && !(role == ElemRole::InlineSidecar && st.flag != 0)
        {
            return None;
        }
        let mut inner_leaves = Vec::new();
        let mut sub_anc: Option<String> = None;
        let mut sub_attrs = Attributes::default();
        let mut sub_d = 0usize;
        let mut scan_idx = enter_idx + 1;
        let mut end_rel = trec.rel_end as usize;
        while let Some(sr) = rec.tape.get(scan_idx) {
            if sr.tag == RecTag::ENTER {
                if sub_d == 0 && role == ElemRole::BlockSidecar {
                    if let Some((ca, cat)) = self.eval_tape_attr_sidecar(p_start, rec, scan_idx) {
                        if ca.is_some() {
                            sub_anc = ca;
                        }
                        sub_attrs.classes.extend(cat.classes);
                        sub_attrs.records.extend(cat.records);
                    }
                }
                sub_d += 1;
            } else if sr.tag == RecTag::EXIT {
                if sub_d == 0 {
                    end_rel = end_rel.max(sr.rel_end as usize);
                    break;
                }
                sub_d -= 1;
            } else if sub_d == 0 && sr.tag != RecTag::HOST {
                let l_txt = (sr.link != NONE_LINK && sr.tag.as_delimiter().is_none())
                    .then(|| rec.aux.texts.get(sr.link as usize).cloned())
                    .flatten();
                inner_leaves.push(WalkLeaf {
                    bounds: Bounds::new(
                        p_start + sr.rel_start as usize,
                        p_start + sr.rel_end as usize,
                    ),
                    tag: sr.tag,
                    flag: sr.flag,
                    rule_or_depth: sr.rule_or_depth,
                    text: l_txt,
                });
            }
            scan_idx += 1;
        }
        let s = p_start + trec.rel_start as usize;
        let e = (p_start + end_rel).max(s);
        let view = shell_lower_view(
            self.text,
            self.table,
            &rec.aux,
            (Bounds::new(s, e), Bounds::new(s, e)),
            &inner_leaves,
            HoleSlice::NONE,
        );
        if role == ElemRole::BlockSidecar || is_anchor_sidecar {
            let lb = spec.semantic.lower_block?;
            return lb(&view, st, Vec::new(), sub_anc, sub_attrs).sidecar;
        }
        let li = spec.semantic.lower_inline?;
        match li(&view, st, Vec::new(), None, Attributes::default()) {
            InlineNodeAction::InlineAttrs { anchor, attrs, .. } => {
                Some(BlockSidecar::Attrs { anchor, attrs })
            }
            _ => None,
        }
    }

    /// Extracts `(anchor, attrs)` from the closing piece of a multi-piece leaf or heading (e.g. Setext `{#id}`).
    fn resolve_closing_sidecars(
        &self,
        scope_info: &ScopeWindowInfo,
        scope_depth: usize,
        base_state: ElemState,
        win_pieces: Option<&Range<usize>>,
    ) -> (ElemState, Option<&'a TapeAux>, Option<String>, Attributes) {
        let mut final_state = base_state;
        let mut final_aux: Option<&'a TapeAux> = None;
        let mut anc = self.resolve_attached_anchor(scope_info);
        let mut attrs = Attributes::default();
        if scope_info.end_piece == 0 {
            return (final_state, final_aux, anc, attrs);
        }
        let mut last_p = scope_info.end_piece - 1;
        if scope_info.anchored && last_p > scope_info.start_piece {
            let is_standalone_id = self.tree.piece_item(last_p).is_some_and(|r| {
                matches!(
                    r.skeleton.scope.first,
                    crate::session::scope::LeftBorder::Anchor { .. }
                ) && r.skeleton.scope.blocks == 1
            });
            if is_standalone_id {
                last_p -= 1;
            }
        }
        let skip_sidecars = win_pieces.is_some_and(|wp| wp.contains(&last_p));
        let Some((p_start, rec)) = self.tree.piece_at(last_p) else {
            return (final_state, final_aux, anc, attrs);
        };
        let base_is_cont = self
            .table
            .spec_of(base_state.rule)
            .is_some_and(|s| s.phase == Phase::Container);
        let base_is_prose = self
            .table
            .spec_of(base_state.rule)
            .and_then(|s| s.block)
            .is_some_and(|b| matches!((b.peer_kind)(base_state), BlockPeerKind::ProseLines { .. }));
        let mut cur_cont_d = rec.entry_state().container_depth();
        let mut has_inherited_leaf = rec.entry_state().tape_leaf().is_some()
            || rec.entry_state().inline_slice_state().is_some();
        let mut local_opens = 0usize;

        for (t_idx, trec) in rec.tape.iter().enumerate() {
            if matches!(trec.tag, RecTag::ENTER | RecTag::EXIT) {
                let is_inline_span =
                    self.table
                        .spec_of(RuleId(trec.rule_or_depth))
                        .is_some_and(|s| {
                            matches!(
                                s.phase,
                                Phase::InlineLexical
                                    | Phase::Bracket
                                    | Phase::Delimiter
                                    | Phase::PostText
                            ) && !matches!(
                                s.semantic.role,
                                ElemRole::BlockSidecar | ElemRole::InlineSidecar
                            )
                        });
                if is_inline_span {
                    continue;
                }
            }
            if trec.tag == RecTag::ENTER {
                if !skip_sidecars
                    && !base_is_cont
                    && has_inherited_leaf
                    && local_opens == 0
                    && cur_cont_d == scope_depth
                {
                    match self.eval_tape_sidecar(p_start, rec, t_idx) {
                        Some(BlockSidecar::Attrs {
                            anchor: a_opt,
                            attrs: at,
                        }) => {
                            if let Some(a) = a_opt {
                                if anc.is_none() {
                                    anc = Some(a);
                                }
                            }
                            attrs.classes.extend(at.classes);
                            attrs.records.extend(at.records);
                        }
                        Some(BlockSidecar::BlockId { id, .. }) if anc.is_none() => {
                            anc = Some(id);
                        }
                        _ => {}
                    }
                }
                local_opens += 1;
            } else if trec.tag == RecTag::EXIT {
                if local_opens > 0 {
                    local_opens -= 1;
                    continue;
                }
                let exit_rule = RuleId(trec.rule_or_depth);
                let exit_is_cont = self
                    .table
                    .spec_of(exit_rule)
                    .is_some_and(|s| s.phase == Phase::Container);
                let matches_frame = if !exit_is_cont && has_inherited_leaf {
                    has_inherited_leaf = false;
                    !base_is_cont && cur_cont_d == scope_depth
                } else if exit_is_cont {
                    cur_cont_d = cur_cont_d.saturating_sub(1);
                    base_is_cont && cur_cont_d == scope_depth && exit_rule == base_state.rule
                } else {
                    false
                };
                if matches_frame
                    && (trec.flag & EXIT_FOLDED) != 0
                    && (trec.flag & EXIT_BEFORE_PIECE) == 0
                {
                    if let Some(&fst) = rec.aux.states.get(trec.link as usize) {
                        let fst_is_prose = self
                            .table
                            .spec_of(fst.rule)
                            .and_then(|s| s.block)
                            .is_some_and(|b| {
                                matches!((b.peer_kind)(fst), BlockPeerKind::ProseLines { .. })
                            });
                        if fst.rule == base_state.rule || (base_is_prose && fst_is_prose) {
                            let keep_aux = fst.rule == final_state.rule
                                && (fst.aux == NONE_LINK || fst.aux == final_state.aux);
                            let old_aux = final_state.aux;
                            final_state = fst;
                            if keep_aux {
                                final_state.aux = old_aux;
                            } else if fst.aux != NONE_LINK {
                                final_aux = Some(&rec.aux);
                            }
                        }
                    }
                }
            }
        }
        (final_state, final_aux, anc, attrs)
    }

    /// Lowers the sub-part window `part` (`1..=k` pieces inside one tile) into a [`Plan`] in `O(log B + part)`.
    #[allow(clippy::too_many_lines)]
    pub(crate) fn plan_part(&self, part: PartSlice, omit_text_data: bool) -> Option<Plan> {
        let pieces = part.pieces;
        if pieces.is_empty() {
            return None;
        }
        let (raw_win_start, first_rec) = self.tree.piece_at(pieces.start)?;
        let (last_start, last_rec) = self.tree.piece_at(pieces.end - 1)?;
        let win_bounds = part
            .sub_bounds
            .unwrap_or_else(|| Bounds::new(raw_win_start, last_start + last_rec.piece_bytes()));
        let win_start = win_bounds.start;

        // 1. Seed pre-existing enclosing container frames and active multi-piece leaf/row frames.
        let entry = first_rec.entry_state();
        let entry_depth = entry.container_depth();
        let mut seeds: Vec<SeedFrame<'a>> = Vec::with_capacity(entry_depth + 2);
        let mut seed_scopes: Vec<(usize, RuleId, Option<ScopeWindowInfo>)> =
            Vec::with_capacity(entry_depth + 2);

        let mut pre_leaf_exited = false;
        let mut pre_cont_keep = entry_depth;
        {
            let mut has_pre_leaf = entry.tape_leaf().is_some();
            for trec in &first_rec.tape {
                if trec.tag == RecTag::EXIT && (trec.flag & EXIT_BEFORE_PIECE) != 0 {
                    let r_id = RuleId(trec.rule_or_depth);
                    let is_cont = self
                        .table
                        .spec_of(r_id)
                        .is_some_and(|s| s.phase == Phase::Container);
                    if !is_cont && has_pre_leaf {
                        has_pre_leaf = false;
                        pre_leaf_exited = true;
                    } else if is_cont {
                        pre_cont_keep = pre_cont_keep.saturating_sub(1);
                    }
                } else {
                    break;
                }
            }
        }

        for (d, &(c_state, _)) in entry.containers.iter().enumerate() {
            let cont_p = if d >= pre_cont_keep && pieces.start > 0 {
                pieces.start - 1
            } else {
                pieces.start
            };
            let scope_opt = self
                .tree
                .container_scope_at(self.table, cont_p, d, self.doc_span_end);
            let (st, aux_ref, start_b, end_b) = if let Some(ref sc) = scope_opt {
                let (ost, oaux, _) = self
                    .find_opener_enter(sc.start_piece, c_state.rule, d)
                    .unwrap_or((c_state, &first_rec.aux, sc.bounds.start));
                (ost, oaux, sc.bounds.start, Some(sc.bounds.end))
            } else {
                (c_state, &first_rec.aux, win_start, None)
            };
            seeds.push(SeedFrame {
                state: st,
                aux: aux_ref,
                start: start_b,
                actual_end: end_b,
                is_path_head: true,
            });
            seed_scopes.push((start_b, st.rule, scope_opt));
        }

        // Seed active multi-piece leaf (`RawLeaf`, `Prose`, `TableRows`) or mid-line inline/row frame!
        let mut active_table_cols: Option<usize> = None;
        if let Some((l_state, _l_flow)) = entry.tape_leaf() {
            let leaf_p = if pre_leaf_exited && pieces.start > 0 {
                pieces.start - 1
            } else {
                pieces.start
            };
            let group_opt = self.resolve_leaf_scope(leaf_p, entry_depth, l_state.rule);
            let (base_st, base_aux, start_b, end_b) = if let Some(ref group) = group_opt {
                let (ost, oaux, _) = self
                    .find_opener_enter(group.start_piece, l_state.rule, entry_depth)
                    .unwrap_or((l_state, &first_rec.aux, group.bounds.start));
                (ost, oaux, group.bounds.start, Some(group.bounds.end))
            } else {
                (l_state, &first_rec.aux, win_start, None)
            };
            if let Some(BlockPeerKind::Table { cols }) = self
                .table
                .spec_of(base_st.rule)
                .and_then(|s| s.block)
                .map(|b| (b.peer_kind)(base_st))
            {
                active_table_cols = Some(cols as usize);
            }
            seeds.push(SeedFrame {
                state: base_st,
                aux: base_aux,
                start: start_b,
                actual_end: end_b,
                is_path_head: true,
            });
            seed_scopes.push((start_b, base_st.rule, group_opt));
        } else if let Some(st_fb) = entry.inline_slice_state() {
            let rule = st_fb.rule;
            let group_opt = self.resolve_leaf_scope(pieces.start, entry_depth, rule);
            let (ost, oaux, start_b, end_b) = if let Some(ref group) = group_opt {
                let (found_st, found_aux, _) = self
                    .find_opener_enter(group.start_piece, rule, entry_depth)
                    .unwrap_or((st_fb, &first_rec.aux, group.bounds.start));
                (
                    found_st,
                    found_aux,
                    group.bounds.start,
                    Some(group.bounds.end),
                )
            } else {
                (st_fb, &first_rec.aux, win_start, None)
            };
            let is_header = self
                .table
                .spec_of(ost.rule)
                .and_then(|s| s.block)
                .is_some_and(|b| (b.peer_kind)(ost) == BlockPeerKind::Header);
            seeds.push(SeedFrame {
                state: ost,
                aux: oaux,
                start: start_b,
                actual_end: end_b,
                is_path_head: !is_header,
            });
            if !is_header {
                seed_scopes.push((start_b, ost.rule, group_opt));
            }
        }

        // Seed mid-row `TableRow` frame when `entry` resumes inside a sliced table row or cell!
        if let Some((is_head, table_cols)) = entry.row_slice_info(self.table) {
            active_table_cols = Some(table_cols as usize);
            if let Some(row_spec) = self.table.rules_in(Phase::FlowLeaf).iter().find(|sp| {
                sp.block.is_some_and(|b| {
                    matches!(
                        (b.peer_kind)(ElemState {
                            rule: sp.id,
                            flag: u16::from(is_head),
                            ..ElemState::default()
                        }),
                        BlockPeerKind::TableRow { .. }
                    )
                })
            }) {
                let row_start = self.find_row_start_byte(pieces.start);
                let row_end = self.find_row_end_byte(pieces.end - 1);
                seeds.push(SeedFrame {
                    state: ElemState {
                        rule: row_spec.id,
                        flag: u16::from(is_head),
                        word_a: table_cols,
                        ..ElemState::default()
                    },
                    aux: &first_rec.aux,
                    start: row_start,
                    actual_end: Some(row_end),
                    is_path_head: true,
                });
                seed_scopes.push((row_start, row_spec.id, None));
            }
            if entry.mid_cell_slice() {
                if let Some(cell_spec) = self.table.rules_in(Phase::FlowLeaf).iter().find(|sp| {
                    sp.block.is_some_and(|b| {
                        (b.peer_kind)(ElemState {
                            rule: sp.id,
                            ..ElemState::default()
                        }) == BlockPeerKind::TableCell
                    })
                }) {
                    seeds.push(SeedFrame {
                        state: ElemState {
                            rule: cell_spec.id,
                            ..ElemState::default()
                        },
                        aux: &first_rec.aux,
                        start: win_start,
                        actual_end: None,
                        is_path_head: false,
                    });
                }
            }
        }

        // Seed cross-piece inline frames open at `pieces.start` and resolve closing offsets
        // of any inline frames remaining open past `pieces.end` in `O((1 + k) log B)`.
        let raw_end_b = last_start + last_rec.piece_bytes();
        let tile_span_opt = self
            .tree
            .tile_of(pieces.start)
            .and_then(|t| self.tree.tile_pieces(t));
        if let Some(ref tp) = tile_span_opt {
            if tp.start < pieces.start {
                let inline_seeds = self.tree.open_inline_seeds_at(
                    self.table,
                    tp.start,
                    pieces.start,
                    raw_win_start,
                );
                for (st, aux_ref, start_b) in inline_seeds {
                    seeds.push(SeedFrame {
                        state: st,
                        aux: aux_ref,
                        start: start_b,
                        actual_end: None,
                        is_path_head: false,
                    });
                }
            }
        }
        let unwound_ends = if let Some(ref tp) = tile_span_opt {
            if pieces.end < tp.end {
                self.tree
                    .open_inline_ends_after(self.table, pieces.end, tp.end, raw_end_b)
            } else {
                Vec::new()
            }
        } else {
            Vec::new()
        };

        // 2. Collect window piece tapes (plus any leading `EXIT_BEFORE_PIECE` closers at `pieces.end`
        //    when the window ends at a line boundary) and run `TapeWalker::lower_window_mode`.
        let first_end_b = raw_win_start + first_rec.piece_bytes();
        let head_rel_end = if pieces.len() == 1 {
            win_bounds.end.saturating_sub(win_bounds.start)
        } else {
            first_end_b.saturating_sub(win_bounds.start)
        };
        let head_tape_buf = first_rec.tape.first().copied().map(|t0| {
            [TapeRec {
                rel_start: 0,
                rel_end: narrow_wide(head_rel_end),
                ..t0
            }]
        });
        let tail_tape_buf = last_rec.tape.first().copied().map(|t0| {
            [TapeRec {
                rel_start: 0,
                rel_end: narrow_wide(win_bounds.end.saturating_sub(last_start)),
                ..t0
            }]
        });
        let mut piece_slices: Vec<(Bounds, &[TapeRec], &'a TapeAux)> =
            Vec::with_capacity(pieces.len() + 1);
        if pieces.len() == 1 {
            if let (Some(sb), Some(ref hb)) = (part.sub_bounds, &head_tape_buf) {
                piece_slices.push((sb, hb, &first_rec.aux));
            } else {
                piece_slices.push((
                    Bounds::new(raw_win_start, raw_end_b),
                    &first_rec.tape,
                    &first_rec.aux,
                ));
            }
        } else {
            let mut cur_b = raw_win_start;
            for (off, rec) in self
                .tree
                .records(pieces.start)
                .take(pieces.len())
                .enumerate()
            {
                let next_b = cur_b + rec.piece_bytes();
                if off == 0 && win_bounds.start > cur_b {
                    if let Some(ref hb) = head_tape_buf {
                        piece_slices.push((Bounds::new(win_bounds.start, next_b), hb, &rec.aux));
                    }
                } else if off + 1 == pieces.len() && win_bounds.end < next_b {
                    if let Some(ref tb) = tail_tape_buf {
                        piece_slices.push((Bounds::new(cur_b, win_bounds.end), tb, &rec.aux));
                    }
                } else {
                    piece_slices.push((Bounds::new(cur_b, next_b), &rec.tape, &rec.aux));
                }
                cur_b = next_b;
            }
        }
        if win_bounds.end == raw_end_b && last_rec.exit_state().ends_line() {
            if let Some(next_rec) = self.tree.piece_item(pieces.end) {
                let lead_exits = next_rec
                    .tape
                    .iter()
                    .take_while(|r| r.tag == RecTag::EXIT && (r.flag & EXIT_BEFORE_PIECE) != 0)
                    .count();
                if lead_exits > 0 {
                    piece_slices.push((
                        Bounds::new(win_bounds.end, win_bounds.end),
                        &next_rec.tape[..lead_exits],
                        &next_rec.aux,
                    ));
                }
            }
        }
        let mut win_out = TapeWalker::lower_window_mode(
            (self.text, self.table),
            Some(self),
            &seeds,
            &piece_slices,
            (win_bounds, omit_text_data),
            &unwound_ends,
        );

        // Check if the final complete block in `root_children` (or innermost container) actually
        // fuses with a standalone `#id#` block identifier in a following tile!
        // When it does, promote that block into a `PlanHead` on `path` with `shell.anchor = Some(id)`!
        let mut heads: Vec<PlanHead> = Vec::new();
        let mut head_nodes_out: Vec<Node> = Vec::new();
        let mut leaf_piece_out: Option<LeafPiece> = None;

        // 3. Build `PlanHead`s from `win_out.path_frames` (inserting peer wrapper heads like
        //    `Kind::List` and `Kind::DefinitionList` / `Kind::Definition` where `wrap_shell` applies).
        let hole_slice = win_out.holes.as_slice();
        let mut cur_scope_depth = 0usize;
        let mut body_children: Vec<BuiltChild> = core::mem::take(&mut win_out.root_children);
        let mut body_leaves: Vec<WalkLeaf> = core::mem::take(&mut win_out.root_leaves);
        let mut body_is_inline = false;
        let mut body_host_delim: Option<u8> = None;
        let mut body_at_start = true;
        let mut body_at_end = true;
        let mut body_is_table_row = false;
        let mut body_excludes_tail_blanks = false;

        for pf in win_out.path_frames {
            let spec_opt = self.table.spec_of(pf.state.rule);
            let bhooks_opt = spec_opt.and_then(|s| s.block);
            let is_cont = spec_opt.is_some_and(|s| s.phase == Phase::Container);
            let pk = bhooks_opt.map_or(
                BlockPeerKind::Plain {
                    takes_anchor: false,
                },
                |b| (b.peer_kind)(pf.state),
            );

            let anchor_piece = if pf.opened_in_win {
                self.tree
                    .piece_at_byte(pf.start)
                    .map_or(pieces.start, |(idx, _, _)| {
                        idx.clamp(pieces.start, pieces.end - 1)
                    })
            } else {
                pieces.start
            };

            // Resolve full bounds, sealed flag, and closing sidecars of `pf` before wrapper heads.
            let seeded_scope = (!pf.opened_in_win)
                .then(|| {
                    seed_scopes
                        .iter()
                        .position(|&(sb, sr, _)| sb == pf.start && sr == pf.state.rule)
                        .map(|pos| seed_scopes.remove(pos).2)
                })
                .flatten();
            let pf_scope = if let Some(sc_opt) = seeded_scope {
                sc_opt
            } else if is_cont {
                self.tree.container_scope_at(
                    self.table,
                    anchor_piece,
                    cur_scope_depth,
                    self.doc_span_end,
                )
            } else if matches!(pk, BlockPeerKind::TableRow { .. }) {
                None
            } else {
                self.resolve_leaf_scope(anchor_piece, cur_scope_depth, pf.state.rule)
            };

            let full_bounds = if let Some(ref sc) = pf_scope {
                sc.bounds
            } else if matches!(pk, BlockPeerKind::TableRow { .. }) {
                Bounds::new(
                    pf.start,
                    pf.end_in_win
                        .unwrap_or_else(|| self.find_row_end_byte(pieces.end - 1)),
                )
            } else {
                Bounds::new(pf.start, pf.end_in_win.unwrap_or(win_bounds.end))
            };
            let full_content_end = pf_scope
                .as_ref()
                .map_or(full_bounds.end, |sc| sc.content_end);
            if !pf.opened_in_win && full_bounds.end < win_bounds.start {
                break;
            }
            if matches!(
                pk,
                BlockPeerKind::RawLines {
                    fenced: false,
                    closer_mask: 0,
                    ..
                }
            ) && !pf.opened_in_win
                && full_bounds.end <= win_bounds.start
            {
                continue;
            }

            let (eff_state, eff_aux_opt, closed_anc, closed_attrs) = if let Some(ref sc) = pf_scope
            {
                self.resolve_closing_sidecars(sc, cur_scope_depth, pf.state, Some(&pieces))
            } else {
                (pf.state, None, None, Attributes::default())
            };
            let eff_aux = eff_aux_opt.unwrap_or(pf.aux);
            let eff_spec = self.table.spec_of(eff_state.rule);
            let eff_bhooks = eff_spec.and_then(|s| s.block);
            let eff_pk = eff_bhooks.map_or(pk, |b| (b.peer_kind)(eff_state));
            let is_sealed = match eff_pk {
                BlockPeerKind::FencedBox { closed } | BlockPeerKind::RawLines { closed, .. } => {
                    closed || pf_scope.as_ref().is_some_and(|s| s.sealed)
                }
                _ => true,
            };

            // Check if this frame has a peer-fused wrapper (`List` or `DefinitionList` / `Definition`)!
            if let Some(wrap_fn) = eff_bhooks.and_then(|b| b.wrap_shell) {
                if let Some(group) = self.tree.peer_group_around(
                    self.table,
                    anchor_piece,
                    cur_scope_depth,
                    self.doc_span_end,
                ) {
                    let (first_st, _, _) = self
                        .find_opener_enter(group.start_piece, eff_state.rule, cur_scope_depth)
                        .unwrap_or((eff_state, eff_aux, group.bounds.start));
                    let wrap_kind = wrap_fn(first_st, !group.loose);
                    let mut wrap_shell = Node::new(wrap_kind, Bounds::new(0, 0));
                    wrap_shell.anchor = self.resolve_attached_anchor(&group);
                    let wrap_opens_here = group.bounds.start >= win_bounds.start;
                    let wrap_opener = wrap_opens_here.then_some(ContainerOpener {
                        bounds: Bounds::new(group.bounds.start, group.bounds.start),
                        head_nodes: 0,
                    });
                    let ext_s = group.bounds.start.max(win_bounds.start);
                    let ext_e = group.bounds.end.min(win_bounds.end).max(ext_s);
                    heads.push(PlanHead {
                        shown: NodeHead {
                            shell: wrap_shell,
                            slot: 0,
                            closed: true,
                            opener: wrap_opener,
                        },
                        bounds: group.bounds,
                        extent: Bounds::new(ext_s, ext_e),
                        rule: None,
                        is_frame: false,
                        is_fenced: false,
                    });
                }
            }

            // If `eff_pk` is `DefTerm` or `DefBody`, emit the enclosing `Kind::Definition` head!
            let mut pushed_def_head = false;
            if matches!(eff_pk, BlockPeerKind::DefTerm | BlockPeerKind::DefBody) {
                if let Some(def_group) = self.find_one_def_group(anchor_piece, cur_scope_depth) {
                    pushed_def_head = true;
                    let def_shell = Node::new(
                        Kind::Definition {
                            term: Vec::new(),
                            bodies: Vec::new(),
                            compact: def_group.def_compact,
                        },
                        Bounds::new(0, 0),
                    );
                    let ext_s = def_group.bounds.start.max(win_bounds.start);
                    let ext_e = def_group.bounds.end.min(win_bounds.end).max(ext_s);
                    if matches!(eff_pk, BlockPeerKind::DefTerm) {
                        let opens_here =
                            pf.opened_in_win && def_group.bounds.start >= win_bounds.start;
                        let opener = opens_here.then_some(ContainerOpener {
                            bounds: Bounds::new(def_group.bounds.start, def_group.bounds.start),
                            head_nodes: 0,
                        });
                        heads.push(PlanHead {
                            shown: NodeHead {
                                shell: def_shell,
                                slot: 0,
                                closed: true,
                                opener,
                            },
                            bounds: def_group.bounds,
                            extent: Bounds::new(ext_s, ext_e),
                            rule: None,
                            is_frame: false,
                            is_fenced: false,
                        });
                    } else {
                        let opens_here = def_group.bounds.start >= win_bounds.start;
                        let mut def_op_end = def_group.bounds.start;
                        let mut def_head_cnt = 0u32;
                        if opens_here {
                            for ch in &mut body_children {
                                let is_dt = self
                                    .table
                                    .spec_of(ch.rule)
                                    .and_then(|s| s.block)
                                    .is_some_and(|b| {
                                        matches!((b.peer_kind)(ch.state), BlockPeerKind::DefTerm)
                                    });
                                if is_dt {
                                    if let Some(mut tn) = ch.node.take() {
                                        def_op_end = tn
                                            .span
                                            .end
                                            .clamp(def_group.bounds.start, win_bounds.end);
                                        if let Kind::Paragraph { ref mut content } = tn.kind {
                                            let inl = core::mem::take(content);
                                            def_head_cnt = narrow_wide(inl.len());
                                            head_nodes_out.extend(inl);
                                        }
                                    }
                                    break;
                                }
                            }
                            def_op_end = def_op_end
                                .max(pf.start.clamp(def_group.bounds.start, win_bounds.end));
                        }
                        let opener = opens_here.then_some(ContainerOpener {
                            bounds: Bounds::new(def_group.bounds.start, def_op_end),
                            head_nodes: def_head_cnt,
                        });
                        heads.push(PlanHead {
                            shown: NodeHead {
                                shell: def_shell,
                                slot: def_group.def_body_slot,
                                closed: true,
                                opener,
                            },
                            bounds: def_group.bounds,
                            extent: Bounds::new(ext_s, ext_e),
                            rule: None,
                            is_frame: false,
                            is_fenced: false,
                        });
                    }
                }
            }

            let ext_s = full_bounds.start.max(win_bounds.start);
            let ext_e = full_bounds.end.min(win_bounds.end).max(ext_s);
            let extent = Bounds::new(ext_s, ext_e);
            let view = shell_lower_view_mode(
                (self.text, self.table),
                eff_aux,
                (extent, full_bounds),
                &pf.leaves,
                hole_slice,
                omit_text_data,
            );

            let (mut shell_kind, mut slot, mut closed_flag) =
                if let Some(shell_fn) = eff_bhooks.and_then(|b| b.shell_of) {
                    shell_fn(&view, eff_state, is_sealed)
                } else {
                    (
                        (eff_spec.expect("spec").semantic.lower)(&view, eff_state, Vec::new()),
                        0,
                        true,
                    )
                };

            let mut frame_children = pf.children;
            let mut head_node_count = 0u32;
            let mut header_anc = pf.attached_anc.or(closed_anc);
            if header_anc.is_none() {
                if let Some(ref sc) = pf_scope {
                    if sc.anchored {
                        header_anc = self.resolve_attached_anchor(sc);
                    } else if matches!(eff_pk, BlockPeerKind::ListItem { .. }) {
                        header_anc = crate::session::tree::resolve_list_item_first_line_anchor(
                            self.tree,
                            self.text,
                            self.table,
                            sc,
                            cur_scope_depth,
                        );
                    }
                }
            }
            if header_anc.is_some() && eff_bhooks.is_some_and(|b| b.is_prose_fallback) {
                let parent_stole_anc = heads.last().is_some_and(|h| {
                    matches!(h.shown.shell.kind, Kind::ListItem { .. })
                        && h.shown.shell.anchor.is_some()
                        && full_bounds.end <= self.text.next_line_end(h.bounds.start)
                });
                if parent_stole_anc {
                    header_anc = None;
                }
            }
            let mut header_attrs = pf.attached_attrs;
            header_attrs.classes.extend(closed_attrs.classes);
            header_attrs.records.extend(closed_attrs.records);

            if !pf.opened_in_win {
                if let Some(ref sc) = pf_scope {
                    if let Some((op_start, op_rec)) = self.tree.piece_at(sc.start_piece) {
                        let mut cur_d = op_rec.entry_state().container_depth();
                        let mut in_aim = false;
                        let mut local_sub = 0usize;
                        for (t_idx, trec) in op_rec.tape.iter().enumerate() {
                            if matches!(trec.tag, RecTag::ENTER | RecTag::EXIT) {
                                let is_inline_span = self
                                    .table
                                    .spec_of(RuleId(trec.rule_or_depth))
                                    .is_some_and(|s| {
                                        matches!(
                                            s.phase,
                                            Phase::InlineLexical
                                                | Phase::Bracket
                                                | Phase::Delimiter
                                                | Phase::PostText
                                        ) && !matches!(
                                            s.semantic.role,
                                            ElemRole::BlockSidecar | ElemRole::InlineSidecar
                                        )
                                    });
                                if is_inline_span {
                                    continue;
                                }
                            }
                            if !in_aim {
                                if trec.tag == RecTag::ENTER {
                                    let r_id = RuleId(trec.rule_or_depth);
                                    if r_id == pf.state.rule && cur_d == cur_scope_depth {
                                        in_aim = true;
                                        local_sub = 0;
                                        continue;
                                    }
                                    if self
                                        .table
                                        .spec_of(r_id)
                                        .is_some_and(|s| s.phase == Phase::Container)
                                    {
                                        cur_d += 1;
                                    }
                                } else if trec.tag == RecTag::EXIT {
                                    let r_id = RuleId(trec.rule_or_depth);
                                    if self
                                        .table
                                        .spec_of(r_id)
                                        .is_some_and(|s| s.phase == Phase::Container)
                                    {
                                        cur_d = cur_d.saturating_sub(1);
                                    }
                                }
                            } else if trec.tag == RecTag::ENTER {
                                if local_sub == 0 {
                                    match self.eval_tape_sidecar(op_start, op_rec, t_idx) {
                                        Some(BlockSidecar::ContainerHeader {
                                            variant,
                                            collapsed,
                                            anchor,
                                            attrs,
                                            ..
                                        }) => {
                                            if let Kind::Callout {
                                                variant: ref mut v_dst,
                                                collapsed: ref mut c_dst,
                                                ..
                                            } = shell_kind
                                            {
                                                *v_dst = variant;
                                                *c_dst = collapsed;
                                                if v_dst.is_some() {
                                                    slot = 1;
                                                }
                                            }
                                            if anchor.is_some() && header_anc.is_none() {
                                                header_anc = anchor;
                                            }
                                            header_attrs.classes.extend(attrs.classes);
                                            header_attrs.records.extend(attrs.records);
                                            let has_win_hdr = frame_children.iter().any(|c| {
                                                matches!(
                                                    c.sidecar,
                                                    Some(BlockSidecar::ContainerHeader { .. })
                                                )
                                            });
                                            if !has_win_hdr
                                                && op_rec
                                                    .exit_state()
                                                    .inline_slice_state()
                                                    .is_some_and(|st| {
                                                        st.rule == RuleId(trec.rule_or_depth)
                                                    })
                                            {
                                                let hdr_r = RuleId(trec.rule_or_depth);
                                                if let Some(ref h_sc) = self.resolve_leaf_scope(
                                                    sc.start_piece,
                                                    cur_scope_depth + 1,
                                                    hdr_r,
                                                ) {
                                                    let (_, _, c_anc, c_attrs) = self
                                                        .resolve_closing_sidecars(
                                                            h_sc,
                                                            cur_scope_depth + 1,
                                                            ElemState {
                                                                rule: hdr_r,
                                                                ..ElemState::default()
                                                            },
                                                            Some(&pieces),
                                                        );
                                                    if c_anc.is_some() && header_anc.is_none() {
                                                        header_anc = c_anc;
                                                    }
                                                    header_attrs.classes.extend(c_attrs.classes);
                                                    header_attrs.records.extend(c_attrs.records);
                                                }
                                            }
                                        }
                                        Some(BlockSidecar::Attrs { anchor, attrs }) => {
                                            if anchor.is_some() && header_anc.is_none() {
                                                header_anc = anchor;
                                            }
                                            header_attrs.classes.extend(attrs.classes);
                                            header_attrs.records.extend(attrs.records);
                                        }
                                        _ => {}
                                    }
                                }
                                local_sub += 1;
                            } else if trec.tag == RecTag::EXIT {
                                if local_sub == 0 {
                                    break;
                                }
                                local_sub -= 1;
                            }
                        }
                    }
                }
            }

            // Extract container head children (`Callout` header/title, `DirectiveLabel`, `Table` head row)!
            let mut head_end_pos = full_bounds.start;
            let mut idx = 0usize;
            while idx < frame_children.len() {
                let is_header_sidecar = matches!(
                    frame_children[idx].sidecar,
                    Some(BlockSidecar::ContainerHeader { .. } | BlockSidecar::Attrs { .. })
                ) || (!is_cont
                    && matches!(
                        frame_children[idx].sidecar,
                        Some(BlockSidecar::BlockId { .. })
                    ));
                if is_header_sidecar {
                    if let Some(sidecar) = frame_children[idx].sidecar.take() {
                        match sidecar {
                            BlockSidecar::ContainerHeader {
                                variant,
                                collapsed,
                                title,
                                anchor,
                                attrs,
                            } => {
                                if let Kind::Callout {
                                    variant: ref mut v_dst,
                                    collapsed: ref mut c_dst,
                                    ..
                                } = shell_kind
                                {
                                    *v_dst = variant;
                                    *c_dst = collapsed;
                                    if v_dst.is_some() {
                                        slot = 1;
                                    }
                                }
                                if anchor.is_some() {
                                    header_anc = anchor;
                                }
                                header_attrs.classes.extend(attrs.classes);
                                header_attrs.records.extend(attrs.records);
                                let hdr_r = frame_children[idx].rule;
                                if last_rec
                                    .exit_state()
                                    .inline_slice_state()
                                    .is_some_and(|st| st.rule == hdr_r)
                                {
                                    if let Some(ref h_sc) = self.resolve_leaf_scope(
                                        pieces.end - 1,
                                        cur_scope_depth + 1,
                                        hdr_r,
                                    ) {
                                        let (_, _, c_anc, c_attrs) = self.resolve_closing_sidecars(
                                            h_sc,
                                            cur_scope_depth + 1,
                                            frame_children[idx].state,
                                            Some(&pieces),
                                        );
                                        if c_anc.is_some() && header_anc.is_none() {
                                            header_anc = c_anc;
                                        }
                                        header_attrs.classes.extend(c_attrs.classes);
                                        header_attrs.records.extend(c_attrs.records);
                                    }
                                }
                                head_end_pos = head_end_pos.max(frame_children[idx].raw_bounds.end);
                                if let Some(title_nodes) = title {
                                    head_node_count += narrow_wide(title_nodes.len());
                                    head_nodes_out.extend(title_nodes);
                                }
                                frame_children.remove(idx);
                                continue;
                            }
                            BlockSidecar::Attrs { anchor, attrs } => {
                                if anchor.is_some() {
                                    header_anc = anchor;
                                }
                                header_attrs.classes.extend(attrs.classes);
                                header_attrs.records.extend(attrs.records);
                                frame_children.remove(idx);
                                continue;
                            }
                            BlockSidecar::BlockId { id, .. } => {
                                header_anc = Some(id);
                                frame_children.remove(idx);
                                continue;
                            }
                            BlockSidecar::TaskStatus(_) => {}
                        }
                    }
                }
                let is_directive_label = matches!(
                    frame_children[idx].node,
                    Some(Node {
                        kind: Kind::DirectiveLabel { .. },
                        ..
                    })
                ) || matches!(
                    frame_children[idx].inline_action,
                    Some(InlineNodeAction::Node(Node {
                        kind: Kind::DirectiveLabel { .. },
                        ..
                    }))
                );
                if is_directive_label && pf.opened_in_win {
                    head_end_pos = head_end_pos.max(frame_children[idx].raw_bounds.end);
                    let mut removed = frame_children.remove(idx);
                    let lbl_node = removed.node.take().or_else(|| match removed.inline_action {
                        Some(InlineNodeAction::Node(n)) => Some(n),
                        _ => None,
                    });
                    if let Some(n) = lbl_node {
                        head_node_count += 1;
                        head_nodes_out.push(n);
                    }
                    continue;
                }
                if matches!(eff_pk, BlockPeerKind::Table { .. }) && pf.opened_in_win && idx == 0 {
                    // First child of a table opener in-window is its `TableRow` head row!
                    let is_head_row = self
                        .table
                        .spec_of(frame_children[0].rule)
                        .and_then(|s| s.block)
                        .is_some_and(|b| {
                            matches!(
                                (b.peer_kind)(frame_children[0].state),
                                BlockPeerKind::TableRow { is_head: true, .. }
                            )
                        });
                    if is_head_row {
                        head_end_pos = head_end_pos.max(frame_children[0].raw_bounds.end);
                        if let Some(row_node) = frame_children.remove(0).node {
                            head_node_count += 1;
                            head_nodes_out.push(row_node);
                        }
                        continue;
                    }
                }
                idx += 1;
            }

            if let BlockPeerKind::Table { cols } = eff_pk {
                active_table_cols = Some(cols as usize);
            }
            if let BlockPeerKind::TableRow { is_head, .. } = eff_pk {
                if is_head {
                    if let Some(parent_table) = heads
                        .iter_mut()
                        .rev()
                        .find(|h| matches!(h.shown.shell.kind, Kind::Table { .. }))
                    {
                        parent_table.shown.slot = 0;
                        if let Some(ref mut op) = parent_table.shown.opener {
                            op.head_nodes = 0;
                        }
                    }
                }
            }

            // Compute `LeafPiece` when `pf` is a verbatim `RawLines` block!
            if !omit_text_data {
                if let Some(lit_fn) = eff_bhooks.and_then(|b| b.piece_literal) {
                    let has_more_after = win_bounds.end < full_content_end;
                    if let Some((p_bounds, p_lit)) = lit_fn(&view, eff_state, has_more_after) {
                        let clamped_p = Bounds::new(
                            p_bounds.start.clamp(win_bounds.start, win_bounds.end),
                            p_bounds.end.clamp(win_bounds.start, win_bounds.end),
                        );
                        leaf_piece_out = Some(LeafPiece {
                            bounds: clamped_p,
                            literal: p_lit,
                        });
                    }
                }
            }

            let mut shell_node = Node::new(shell_kind, Bounds::new(0, 0));
            if eff_bhooks.is_none_or(|b| (b.accepts_block_attrs)(eff_state)) {
                attach_attrs_to_node(&mut shell_node, header_anc, header_attrs);
            }
            if matches!(
                shell_node.kind,
                Kind::CodeBlock {
                    fenced: true,
                    closed: false,
                    ..
                }
            ) && is_sealed
            {
                if let Kind::CodeBlock { ref mut closed, .. } = shell_node.kind {
                    *closed = true;
                }
                closed_flag = true;
            }

            // Skip `DEFINITION_TERM` / `DEFINITION_BODY` itself as a separate `NodeHead` because
            // `Kind::Definition` holds its term at `slot = 0` and bodies at `slot = 1..=bodies.len()`!
            if pushed_def_head && matches!(eff_pk, BlockPeerKind::DefTerm | BlockPeerKind::DefBody)
            {
                let is_term = matches!(eff_pk, BlockPeerKind::DefTerm);
                body_children = frame_children;
                body_leaves = pf.leaves;
                body_is_inline = is_term;
                body_host_delim = is_term
                    .then(|| eff_bhooks.and_then(|b| b.host_delim))
                    .flatten();
                body_at_start = win_bounds.start <= full_bounds.start || entry.ends_line();
                body_at_end = win_bounds.end >= full_bounds.end;
                body_is_table_row = false;
                body_excludes_tail_blanks = eff_bhooks.is_some_and(|b| b.excludes_tail_blanks);
                if is_cont {
                    cur_scope_depth += 1;
                }
                continue;
            }

            let opens_in_win = pf.opened_in_win && full_bounds.start >= win_bounds.start;
            let opener = opens_in_win.then(|| {
                let first_content = frame_children
                    .first()
                    .map(|c| c.raw_bounds.start)
                    .or_else(|| {
                        pf.leaves
                            .iter()
                            .find(|l| l.tag == RecTag::CONTENT)
                            .map(|l| l.bounds.start)
                    })
                    .unwrap_or(head_end_pos)
                    .clamp(full_bounds.start, win_bounds.end);
                ContainerOpener {
                    bounds: Bounds::new(
                        full_bounds.start,
                        first_content.max(head_end_pos).min(win_bounds.end),
                    ),
                    head_nodes: head_node_count,
                }
            });

            if matches!(shell_node.kind, Kind::Callout { .. })
                && frame_children.is_empty()
                && strip_line_end(self.text, win_bounds) <= head_end_pos
            {
                slot = 0;
            }

            let is_fenced = matches!(
                eff_pk,
                BlockPeerKind::FencedBox { .. } | BlockPeerKind::RawLines { .. }
            );

            heads.push(PlanHead {
                shown: NodeHead {
                    shell: shell_node,
                    slot,
                    closed: closed_flag,
                    opener,
                },
                bounds: full_bounds,
                extent,
                rule: Some(eff_state.rule),
                is_frame: is_cont,
                is_fenced,
            });

            body_children = frame_children;
            body_leaves = pf.leaves;
            body_is_inline = matches!(eff_pk, BlockPeerKind::ProseLines { .. })
                || (!is_cont
                    && (entry.inline_slice_state().is_some()
                        || last_rec.exit_state().inline_slice_state().is_some()));
            body_host_delim = eff_bhooks.and_then(|b| b.host_delim);
            body_at_start = win_bounds.start <= full_bounds.start || entry.ends_line();
            body_at_end = win_bounds.end >= full_bounds.end;
            body_is_table_row = matches!(eff_pk, BlockPeerKind::TableRow { .. });
            body_excludes_tail_blanks = eff_bhooks.is_some_and(|b| b.excludes_tail_blanks);

            if is_cont {
                cur_scope_depth += 1;
            }
        }

        // 4. Assemble the body nodes of the innermost container (or document root).
        let mut final_nodes = head_nodes_out;
        if body_is_inline {
            let inline_nodes = assemble_inline_slice(
                self.text,
                Some(self.table),
                hole_slice,
                &body_leaves,
                body_children,
                (body_host_delim, body_at_start, body_at_end),
            );
            final_nodes.extend(inline_nodes);
        } else if body_is_table_row {
            let cells_before = self.tree.cells_before(pieces.start);
            let mut col_ord = cells_before;
            for child in body_children {
                if let Some(cell_node) = child.node {
                    if active_table_cols.is_none_or(|max_cols| col_ord < max_cols) {
                        final_nodes.push(cell_node);
                    }
                    col_ord += 1;
                }
            }
            // Pad short closed table row at end of row up to `max_cols`!
            let row_ends_here = last_rec.exit_state().ends_line();
            if let Some(max_cols) = active_table_cols {
                if row_ends_here && col_ord < max_cols {
                    let row_floor = heads
                        .iter()
                        .rev()
                        .find(|h| matches!(h.shown.shell.kind, Kind::TableRow { .. }))
                        .map_or(win_bounds.start, |h| h.bounds.start.max(win_bounds.start));
                    let pad_end = strip_line_end(self.text, win_bounds);
                    let pad_start = pad_end.saturating_sub(1).max(row_floor);
                    while col_ord < max_cols {
                        final_nodes.push(Node::new(
                            Kind::TableCell {
                                content: Vec::new(),
                            },
                            Bounds::new(pad_start, pad_end),
                        ));
                        col_ord += 1;
                    }
                }
            }
        } else {
            let outer_clamps_here = last_rec.exit_state().ends_line()
                && ((body_excludes_tail_blanks
                    && cur_scope_depth > 0
                    && self.tree.frame_has_no_blocks_after(
                        self.table,
                        cur_scope_depth,
                        pieces.clone(),
                        false,
                    ))
                    || first_rec
                        .entry_state()
                        .containers
                        .iter()
                        .enumerate()
                        .take(cur_scope_depth)
                        .any(|(d, &(cst, _))| {
                            self.table
                                .spec_of(cst.rule)
                                .and_then(|s| s.block)
                                .is_some_and(|b| b.excludes_tail_blanks)
                                && self.tree.frame_has_no_blocks_after(
                                    self.table,
                                    d + 1,
                                    pieces.clone(),
                                    true,
                                )
                        }));

            // Check if complete 1-tile peers (`ListItem`, `DefTerm`, `DefBody`) in `body_children`
            // belong to a multi-tile `List`, `DefinitionList`, or `Definition` reaching outside `win_bounds`!
            if let Some(first_nb_idx) = body_children
                .iter()
                .position(|c| c.role != ElemRole::BlankLine)
            {
                let first_nb_byte = body_children[first_nb_idx].raw_bounds.start;
                let nb_piece = self
                    .tree
                    .piece_at_byte(first_nb_byte)
                    .map_or(pieces.start, |(p, _, _)| {
                        p.clamp(pieces.start, pieces.end.saturating_sub(1))
                    });
                let c_rule = body_children[first_nb_idx].rule;
                let c_state = body_children[first_nb_idx].state;
                let c_bhooks = self.table.spec_of(c_rule).and_then(|s| s.block);
                let c_pk = c_bhooks.map(|b| (b.peer_kind)(c_state));
                if let Some(wrap_fn) = c_bhooks.and_then(|b| b.wrap_shell) {
                    if let Some(group) = self.tree.peer_group_around(
                        self.table,
                        nb_piece,
                        cur_scope_depth,
                        self.doc_span_end,
                    ) {
                        let reaches_outside = group.bounds.start < win_bounds.start
                            || group.bounds.end > win_bounds.end;
                        if reaches_outside {
                            let (first_st, _, _) = self
                                .find_opener_enter(group.start_piece, c_rule, cur_scope_depth)
                                .unwrap_or((c_state, &first_rec.aux, group.bounds.start));
                            let mut wrap_shell =
                                Node::new(wrap_fn(first_st, !group.loose), Bounds::new(0, 0));
                            wrap_shell.anchor = self.resolve_attached_anchor(&group);
                            let wrap_opens_here = group.bounds.start >= win_bounds.start;
                            let wrap_opener = wrap_opens_here.then_some(ContainerOpener {
                                bounds: Bounds::new(group.bounds.start, group.bounds.start),
                                head_nodes: 0,
                            });
                            let ext_s = group.bounds.start.max(win_bounds.start);
                            let ext_e = group.bounds.end.min(win_bounds.end).max(ext_s);
                            heads.push(PlanHead {
                                shown: NodeHead {
                                    shell: wrap_shell,
                                    slot: 0,
                                    closed: true,
                                    opener: wrap_opener,
                                },
                                bounds: group.bounds,
                                extent: Bounds::new(ext_s, ext_e),
                                rule: None,
                                is_frame: false,
                                is_fenced: false,
                            });
                        }
                    }
                }

                if matches!(c_pk, Some(BlockPeerKind::DefTerm | BlockPeerKind::DefBody)) {
                    if let Some(def_group) = self.find_one_def_group(nb_piece, cur_scope_depth) {
                        let reaches_outside = def_group.bounds.start < win_bounds.start
                            || def_group.bounds.end > win_bounds.end;
                        if reaches_outside {
                            let def_shell = Node::new(
                                Kind::Definition {
                                    term: Vec::new(),
                                    bodies: Vec::new(),
                                    compact: def_group.def_compact,
                                },
                                Bounds::new(0, 0),
                            );
                            let ext_s = def_group.bounds.start.max(win_bounds.start);
                            let ext_e = def_group.bounds.end.min(win_bounds.end).max(ext_s);
                            if matches!(c_pk, Some(BlockPeerKind::DefTerm)) {
                                let (term_end, term_inlines) =
                                    if let Some(mut tn) = body_children[first_nb_idx].node.take() {
                                        let te = tn.span.end;
                                        let ti = match &mut tn.kind {
                                            Kind::Paragraph { content } => core::mem::take(content),
                                            _ => Vec::new(),
                                        };
                                        (te, ti)
                                    } else {
                                        (body_children[first_nb_idx].raw_bounds.end, Vec::new())
                                    };
                                let head_cnt = narrow_wide(term_inlines.len());
                                final_nodes.extend(term_inlines);
                                for ch in body_children.iter_mut().skip(first_nb_idx + 1) {
                                    if let Some(mut dn) = ch.node.take() {
                                        if let Kind::Definition { ref mut bodies, .. } = dn.kind {
                                            for b_list in core::mem::take(bodies) {
                                                final_nodes.extend(b_list);
                                            }
                                        }
                                    }
                                }
                                body_children.clear();
                                let opens_here = def_group.bounds.start >= win_bounds.start;
                                let op_end = term_end.clamp(def_group.bounds.start, win_bounds.end);
                                heads.push(PlanHead {
                                    shown: NodeHead {
                                        shell: def_shell,
                                        slot: 1,
                                        closed: true,
                                        opener: opens_here.then_some(ContainerOpener {
                                            bounds: Bounds::new(def_group.bounds.start, op_end),
                                            head_nodes: head_cnt,
                                        }),
                                    },
                                    bounds: def_group.bounds,
                                    extent: Bounds::new(ext_s, ext_e),
                                    rule: None,
                                    is_frame: false,
                                    is_fenced: false,
                                });
                            } else {
                                let inner_nodes =
                                    if let Some(mut dn) = body_children[first_nb_idx].node.take() {
                                        match &mut dn.kind {
                                            Kind::Definition { bodies, .. } => {
                                                bodies.pop().unwrap_or_default()
                                            }
                                            _ => Vec::new(),
                                        }
                                    } else {
                                        Vec::new()
                                    };
                                body_children.clear();
                                let opens_here = def_group.bounds.start >= win_bounds.start;
                                heads.push(PlanHead {
                                    shown: NodeHead {
                                        shell: def_shell,
                                        slot: def_group.def_body_slot,
                                        closed: true,
                                        opener: opens_here.then_some(ContainerOpener {
                                            bounds: Bounds::new(
                                                def_group.bounds.start,
                                                def_group.bounds.start,
                                            ),
                                            head_nodes: 0,
                                        }),
                                    },
                                    bounds: def_group.bounds,
                                    extent: Bounds::new(ext_s, ext_e),
                                    rule: None,
                                    is_frame: false,
                                    is_fenced: false,
                                });
                                final_nodes.extend(inner_nodes);
                            }
                        }
                    }
                }

                if let Some(BlockPeerKind::Table { cols }) = c_pk {
                    if let Some(group) = self.tree.peer_group_around(
                        self.table,
                        nb_piece,
                        cur_scope_depth,
                        self.doc_span_end,
                    ) {
                        let reaches_outside = group.bounds.start < win_bounds.start
                            || group.bounds.end > win_bounds.end;
                        if reaches_outside {
                            let ext_s = group.bounds.start.max(win_bounds.start);
                            let ext_e = group.bounds.end.min(win_bounds.end).max(ext_s);
                            active_table_cols = Some(cols as usize);
                            let mut table_shell = Node::new(
                                Kind::Table {
                                    columns: Vec::new(),
                                    head: Vec::new(),
                                    content: Vec::new(),
                                },
                                Bounds::new(0, 0),
                            );
                            table_shell.anchor = self.resolve_attached_anchor(&group);
                            let mut next_rows: Vec<BuiltChild> = Vec::new();
                            let mut head_part: Vec<Node> = Vec::new();
                            let mut table_raw_end = group.bounds.start;
                            for child in body_children.drain(..) {
                                table_raw_end = table_raw_end.max(child.raw_bounds.end);
                                let c_st = child.state;
                                let c_r = child.rule;
                                if let Some(mut cn) = child.node {
                                    if let Kind::Table {
                                        ref mut head,
                                        ref mut content,
                                        ..
                                    } = cn.kind
                                    {
                                        head_part.append(head);
                                        for rn in core::mem::take(content) {
                                            let sp = rn.span;
                                            next_rows
                                                .push(BuiltChild::block_node(c_r, c_st, sp, rn));
                                        }
                                    }
                                }
                            }
                            body_children = next_rows;
                            let opens_here = group.bounds.start >= win_bounds.start;
                            let head_cnt = narrow_wide(head_part.len());
                            let op_end = if body_children.is_empty() {
                                table_raw_end.clamp(group.bounds.start, win_bounds.end)
                            } else {
                                head_part
                                    .last()
                                    .map_or(group.bounds.start, |n| n.span.end)
                                    .clamp(group.bounds.start, win_bounds.end)
                            };
                            final_nodes.extend(head_part);
                            heads.push(PlanHead {
                                shown: NodeHead {
                                    shell: table_shell,
                                    slot: 1,
                                    closed: true,
                                    opener: opens_here.then_some(ContainerOpener {
                                        bounds: Bounds::new(group.bounds.start, op_end),
                                        head_nodes: head_cnt,
                                    }),
                                },
                                bounds: group.bounds,
                                extent: Bounds::new(ext_s, ext_e),
                                rule: Some(c_rule),
                                is_frame: false,
                                is_fenced: false,
                            });
                        }
                    }
                }
            }

            // Check if a trailing block in `body_children` attaches a `#id#` in a subsequent piece!
            self.promote_anchored_peer_if_needed(
                (&pieces, win_bounds, cur_scope_depth),
                &seeds,
                &mut body_children,
                &mut heads,
                &mut final_nodes,
                &mut active_table_cols,
            );

            let is_table_body = heads
                .last()
                .is_some_and(|h| matches!(h.shown.shell.kind, Kind::Table { .. }));
            let is_list_body = heads
                .last()
                .is_some_and(|h| matches!(h.shown.shell.kind, Kind::List { .. }));
            let in_def_list = heads
                .last()
                .is_some_and(|h| matches!(h.shown.shell.kind, Kind::DefinitionList { .. }));
            if is_table_body {
                for child in body_children {
                    if let Some(mut row_node) = child.node {
                        if let Some(max_cols) = active_table_cols {
                            if let Kind::TableRow { ref mut cells } = row_node.kind {
                                if cells.len() > max_cols {
                                    cells.truncate(max_cols);
                                }
                                let pad_end = row_node.span.end;
                                let pad_start = pad_end.saturating_sub(1).max(row_node.span.start);
                                while cells.len() < max_cols {
                                    cells.push(Node::new(
                                        Kind::TableCell {
                                            content: Vec::new(),
                                        },
                                        Bounds::new(pad_start, pad_end),
                                    ));
                                }
                            }
                        }
                        final_nodes.push(row_node);
                    }
                }
            } else if is_list_body {
                let mut list_items: Vec<Node> = Vec::new();
                let mut last_untrimmed: Option<usize> = None;
                for child in body_children {
                    let u_end = child.untrimmed_content_end;
                    if let Some(item_node) = child.node {
                        last_untrimmed = u_end.or(Some(item_node.span.end));
                        list_items.push(item_node);
                    }
                }
                if outer_clamps_here {
                    clamp_last_spine(&mut list_items, last_untrimmed);
                }
                final_nodes.extend(list_items);
            } else if !body_children.is_empty() {
                let mut item_anchor_dst: Option<String> = None;
                let item_open_line_end = heads.last().and_then(|h| {
                    (matches!(h.shown.shell.kind, Kind::ListItem { .. })
                        && h.shown.opener.is_some())
                    .then(|| self.text.next_line_end(h.bounds.start))
                });
                let first_line_hook = item_open_line_end.map(|ole| (ole, &mut item_anchor_dst));
                let mut seq = assemble_block_sequence(
                    self.text,
                    self.table,
                    hole_slice,
                    self.text.len_bytes(),
                    win_bounds.end,
                    &mut body_children,
                    first_line_hook,
                );
                if let Some(anc) = item_anchor_dst {
                    if let Some(last_head) = heads.last_mut() {
                        last_head.shown.shell.anchor = Some(anc);
                    }
                }
                if outer_clamps_here {
                    clamp_last_spine(&mut seq.content, seq.last_untrimmed_end);
                }
                if heads.is_empty() {
                    if let Some(meta) = seq.metadata {
                        final_nodes.push(*meta);
                    }
                }
                if in_def_list {
                    for mut item in seq.content {
                        if let Kind::DefinitionList {
                            ref mut definitions,
                        } = item.kind
                        {
                            final_nodes.append(definitions);
                        } else {
                            final_nodes.push(item);
                        }
                    }
                } else {
                    final_nodes.extend(seq.content);
                }
            }
        }

        // Update `opener.bounds.end` where body content starts in `final_nodes`.
        let mut head_offset = 0usize;
        for head in &mut heads {
            if let Some(ref mut op) = head.shown.opener {
                head_offset += op.head_nodes as usize;
                let after_head = final_nodes.get(head_offset).map(|n| n.span.start);
                if let Some(first_start) = after_head {
                    if first_start >= op.bounds.start && first_start <= win_bounds.end {
                        op.bounds.end = op.bounds.end.max(first_start);
                    }
                }
            }
        }

        Some(Plan {
            bounds: win_bounds,
            heads,
            nodes: final_nodes,
            piece: leaf_piece_out,
        })
    }

    fn resolve_leaf_scope(
        &self,
        anchor_piece: usize,
        scope_depth: usize,
        rule: RuleId,
    ) -> Option<ScopeWindowInfo> {
        let count = self.tree.piece_count();
        let (anchor_start, anchor_rec) = self.tree.piece_at(anchor_piece)?;
        let leaf_exited_before = |r: &crate::session::tree::PieceRecord| -> bool {
            r.entry_state().tape_leaf().is_some_and(|(st, _)| {
                r.skeleton
                    .block_tape
                    .iter()
                    .take_while(|tr| tr.tag != RecTag::ENTER && tr.tag != RecTag::HOST)
                    .any(|tr| {
                        tr.tag == RecTag::EXIT
                            && (tr.flag & EXIT_BEFORE_PIECE) != 0
                            && (tr.rule_or_depth == st.rule.0
                                || (tr.flag & EXIT_FOLDED) != 0
                                || self
                                    .table
                                    .spec_of(RuleId(tr.rule_or_depth))
                                    .is_some_and(|s| s.phase == Phase::Container))
                    })
            })
        };
        let open_rule = if anchor_rec.entry_state().container_depth() == scope_depth
            && !leaf_exited_before(anchor_rec)
        {
            anchor_rec
                .entry_state()
                .tape_leaf()
                .map_or(rule, |(st, _)| st.rule)
        } else {
            rule
        };
        let leaf_continues_in = |p: usize| -> bool {
            self.tree.piece_item(p).is_some_and(|r| {
                let es = r.entry_state();
                es.container_depth() == scope_depth
                    && !leaf_exited_before(r)
                    && (es
                        .tape_leaf()
                        .is_some_and(|(st, _)| st.rule == rule || st.rule == open_rule)
                        || es
                            .inline_slice_state()
                            .is_some_and(|st| st.rule == rule || st.rule == open_rule))
            })
        };
        let leaf_exits_open = |p: usize| -> bool {
            self.tree.piece_item(p).is_some_and(|r| {
                let xs = r.exit_state();
                xs.container_depth() == scope_depth
                    && (xs
                        .tape_leaf()
                        .is_some_and(|(st, _)| st.rule == rule || st.rule == open_rule)
                        || xs
                            .inline_slice_state()
                            .is_some_and(|st| st.rule == rule || st.rule == open_rule))
            })
        };
        let line_end_piece_from = |from_p: usize| -> usize {
            let Some((e_byte, e_rec)) = self.tree.piece_at(from_p) else {
                return from_p;
            };
            if e_rec
                .exit_state()
                .inline_slice_state()
                .is_some_and(|st| st.rule == rule)
            {
                let le_end = self.text.next_line_end(e_byte);
                self.tree
                    .piece_at_byte(le_end.saturating_sub(1).max(e_byte))
                    .map_or(from_p, |(idx, _, _)| idx)
            } else {
                from_p
            }
        };

        let line_first_piece = if anchor_rec
            .entry_state()
            .inline_slice_state()
            .is_some_and(|st| st.rule == rule)
        {
            let ls = self.text.line_start_from(anchor_start);
            self.tree
                .piece_at_byte(ls)
                .map_or(anchor_piece, |(idx, _, _)| idx)
        } else {
            anchor_piece
        };
        let line_last_piece = line_end_piece_from(anchor_piece);
        let (lf_start, lf_rec) = self.tree.piece_at(line_first_piece)?;
        let next_is_anchor = self.tree.piece_item(line_last_piece + 1).is_some_and(|r| {
            matches!(
                r.skeleton.scope.first,
                crate::session::scope::LeftBorder::Anchor { .. }
            )
        });
        let is_one_line_leaf = line_first_piece < line_last_piece
            && lf_rec
                .exit_state()
                .inline_slice_state()
                .is_some_and(|st| st.rule == rule)
            && !leaf_continues_in(line_first_piece)
            && !leaf_exits_open(line_last_piece)
            && !lf_rec.skeleton.scope.anchored
            && !self
                .tree
                .piece_item(line_last_piece)
                .is_some_and(|r| r.skeleton.scope.anchored)
            && !next_is_anchor;

        if !is_one_line_leaf
            && (lf_rec.skeleton.kept_depth >= scope_depth || leaf_continues_in(line_first_piece))
        {
            let mut group = self.tree.peer_group_around(
                self.table,
                line_first_piece,
                scope_depth,
                self.doc_span_end,
            )?;
            let mut stepped_left = false;
            while group.start_piece > 0 && leaf_continues_in(group.start_piece) {
                let prev_start = group.start_piece;
                if let Some((s_byte, _)) = self.tree.piece_at(prev_start) {
                    let ls0 = self.text.line_start_from(s_byte);
                    if let Some((p0, _, _)) = self.tree.piece_at_byte(ls0) {
                        if p0 < group.start_piece {
                            group.start_piece = p0;
                            stepped_left = true;
                        }
                    }
                }
                if group.start_piece == prev_start {
                    if let Some((prev_b, _)) = self.tree.piece_at(prev_start - 1) {
                        let prev_ls = self.text.line_start_from(prev_b);
                        let cand_p = self
                            .tree
                            .piece_at_byte(prev_ls)
                            .map_or(prev_start - 1, |(p, _, _)| p.min(prev_start - 1));
                        let next_p = self
                            .tree
                            .peer_group_around(self.table, cand_p, scope_depth, self.doc_span_end)
                            .map_or(cand_p, |peer_w| peer_w.start_piece.min(cand_p));
                        group.start_piece = next_p;
                        stepped_left = true;
                    } else {
                        break;
                    }
                }
            }
            if stepped_left {
                if let Some((_, _, mut open_pos)) = self
                    .find_opener_enter(group.start_piece, open_rule, scope_depth)
                    .or_else(|| self.find_opener_enter(group.start_piece, rule, scope_depth))
                {
                    while open_pos < group.bounds.end
                        && matches!(self.text.byte_at(open_pos), Some(b' ' | b'\t'))
                    {
                        open_pos += 1;
                    }
                    group.bounds.start = open_pos.min(group.bounds.end);
                }
            }
            if group.end_piece < count && leaf_exits_open(group.end_piece - 1) {
                let q = line_end_piece_from(group.end_piece);
                if let Some((closed_in_q, end_b, is_sealed)) =
                    self.inspect_leaf_exit_in_piece(q, scope_depth, rule)
                {
                    group.end_piece = if closed_in_q { q + 1 } else { q };
                    group.bounds.end = end_b.max(group.bounds.start);
                    group.sealed = is_sealed;
                }
            }
            return Some(group);
        }

        let (_, _, mut open_pos) = self.find_opener_enter(line_first_piece, rule, scope_depth)?;
        let lf_end = lf_start + lf_rec.piece_bytes();
        while open_pos < lf_end && matches!(self.text.byte_at(open_pos), Some(b' ' | b'\t')) {
            open_pos += 1;
        }
        if !leaf_exits_open(line_last_piece) {
            let (tail_start, tail_rec) = self.tree.piece_at(line_last_piece)?;
            let tail_end = tail_start + tail_rec.piece_bytes();
            let (_, end_b, is_sealed) = self
                .inspect_leaf_exit_in_piece(line_last_piece, scope_depth, rule)
                .unwrap_or((true, tail_end, true));
            return Some(ScopeWindowInfo {
                start_piece: line_first_piece,
                end_piece: line_last_piece + 1,
                bounds: Bounds::new(open_pos, end_b.max(open_pos)),
                content_end: end_b.max(open_pos),
                sealed: is_sealed,
                loose: false,
                def_compact: true,
                anchored: false,
                def_body_slot: 1,
            });
        }
        let next_p = line_last_piece + 1;
        if next_p >= count {
            return Some(ScopeWindowInfo {
                start_piece: line_first_piece,
                end_piece: next_p,
                bounds: Bounds::new(open_pos, self.doc_span_end.max(open_pos)),
                content_end: self.doc_span_end.max(open_pos),
                sealed: false,
                loose: false,
                def_compact: true,
                anchored: false,
                def_body_slot: 1,
            });
        }
        if self
            .tree
            .piece_item(next_p)
            .is_some_and(|r| r.skeleton.kept_depth >= scope_depth)
            || leaf_continues_in(next_p)
        {
            let mut group =
                self.tree
                    .peer_group_around(self.table, next_p, scope_depth, self.doc_span_end)?;
            group.start_piece = group.start_piece.min(line_first_piece);
            group.bounds.start = group.bounds.start.min(open_pos).min(group.bounds.end);
            if group.end_piece < count && leaf_exits_open(group.end_piece - 1) {
                let q = line_end_piece_from(group.end_piece);
                if let Some((closed_in_q, end_b, is_sealed)) =
                    self.inspect_leaf_exit_in_piece(q, scope_depth, rule)
                {
                    group.end_piece = if closed_in_q { q + 1 } else { q };
                    group.bounds.end = end_b.max(group.bounds.start);
                    group.content_end = group.bounds.end;
                    group.sealed = is_sealed;
                }
            }
            return Some(group);
        }
        let q = line_end_piece_from(next_p);
        let (closed_in_q, end_b, is_sealed) =
            self.inspect_leaf_exit_in_piece(q, scope_depth, rule)?;
        let end_piece = if closed_in_q { q + 1 } else { q };
        Some(ScopeWindowInfo {
            start_piece: line_first_piece,
            end_piece,
            bounds: Bounds::new(open_pos, end_b.max(open_pos)),
            content_end: end_b.max(open_pos),
            sealed: is_sealed,
            loose: false,
            def_compact: true,
            anchored: false,
            def_body_slot: 1,
        })
    }

    fn inspect_leaf_exit_in_piece(
        &self,
        piece_idx: usize,
        scope_depth: usize,
        rule: RuleId,
    ) -> Option<(bool, usize, bool)> {
        let (p_start, rec) = self.tree.piece_at(piece_idx)?;
        let mut cur_d = rec.entry_state().container_depth();
        for trec in &rec.tape {
            if trec.tag == RecTag::ENTER {
                let r = RuleId(trec.rule_or_depth);
                if self
                    .table
                    .spec_of(r)
                    .is_some_and(|s| s.phase == Phase::Container)
                {
                    cur_d += 1;
                }
            } else if trec.tag == RecTag::EXIT {
                let r = RuleId(trec.rule_or_depth);
                if self
                    .table
                    .spec_of(r)
                    .is_some_and(|s| s.phase == Phase::Container)
                {
                    cur_d = cur_d.saturating_sub(1);
                    continue;
                }
                if r == rule && cur_d == scope_depth {
                    if (trec.flag & EXIT_BEFORE_PIECE) != 0 {
                        let prev_end = if piece_idx > 0 {
                            self.tree
                                .piece_at(piece_idx - 1)
                                .map_or(p_start, |(bs, pr)| {
                                    strip_line_end(
                                        self.text,
                                        Bounds::new(bs, bs + pr.piece_bytes()),
                                    )
                                })
                        } else {
                            p_start
                        };
                        return Some((false, prev_end, false));
                    }
                    let end_b = p_start + (trec.rel_end as usize).min(rec.piece_bytes());
                    let has_close_delim = rec.tape.iter().any(|r| {
                        r.tag == RecTag::delimiter(MarkRole::Close, MarkState::Paired)
                            && r.rule_or_depth == rule.0
                    });
                    let st = ((trec.flag & EXIT_FOLDED) != 0)
                        .then(|| rec.aux.states.get(trec.link as usize).copied())
                        .flatten()
                        .unwrap_or(ElemState {
                            rule,
                            ..ElemState::default()
                        });
                    let pk = self
                        .table
                        .spec_of(st.rule)
                        .and_then(|s| s.block)
                        .map(|b| (b.peer_kind)(st));
                    let is_sealed = match pk {
                        Some(
                            BlockPeerKind::FencedBox { closed }
                            | BlockPeerKind::RawLines { closed, .. },
                        ) => closed || has_close_delim,
                        _ => true,
                    };
                    return Some((true, end_b, is_sealed));
                }
            }
        }
        None
    }

    fn promote_anchored_peer_if_needed(
        &self,
        (pieces, win_bounds, scope_depth): (&Range<usize>, Bounds, usize),
        seeds: &[SeedFrame<'a>],
        body_children: &mut Vec<BuiltChild>,
        heads: &mut Vec<PlanHead>,
        head_nodes_out: &mut Vec<Node>,
        active_table_cols: &mut Option<usize>,
    ) {
        // Case A: `body_children` ends with a block (plus optional trailing blanks) whose peer group extends into a following `#id#` piece.
        let last_non_blank_idx = body_children
            .iter()
            .rposition(|c| c.role != ElemRole::BlankLine);
        if let Some(nb_idx) = last_non_blank_idx {
            if body_children[nb_idx].accepts_tail_block_id {
                if let Some(group) = self.tree.tail_peer_group_around(
                    self.table,
                    pieces.end - 1,
                    scope_depth,
                    self.doc_span_end,
                ) {
                    if group.anchored && group.bounds.end > win_bounds.end {
                        body_children.truncate(nb_idx + 1);
                        if let Some(built) = body_children.pop() {
                            if let Some(mut shell) = built.node {
                                shell.anchor = self.resolve_attached_anchor(&group);
                                let (slot, head_part, inner, table_cols) =
                                    split_node_into_shell(&mut shell);
                                if let Some(cols) = table_cols {
                                    *active_table_cols = Some(cols);
                                }
                                shell.span = Bounds::new(0, 0);
                                let head_cnt = narrow_wide(head_part.len());
                                let head_end = head_part
                                    .last()
                                    .map_or(group.bounds.start, |n| n.span.end)
                                    .clamp(group.bounds.start, win_bounds.end);
                                head_nodes_out.extend(head_part);
                                let opens_here = group.bounds.start >= win_bounds.start;
                                heads.push(PlanHead {
                                    shown: NodeHead {
                                        shell,
                                        slot,
                                        closed: true,
                                        opener: opens_here.then_some(ContainerOpener {
                                            bounds: Bounds::new(group.bounds.start, head_end),
                                            head_nodes: head_cnt,
                                        }),
                                    },
                                    bounds: group.bounds,
                                    extent: Bounds::new(
                                        group.bounds.start.max(win_bounds.start),
                                        win_bounds.end,
                                    ),
                                    rule: Some(built.rule),
                                    is_frame: false,
                                    is_fenced: false,
                                });
                                for n in inner {
                                    let sp = n.span;
                                    body_children.push(BuiltChild::block_node(
                                        built.rule,
                                        built.state,
                                        sp,
                                        n,
                                    ));
                                }
                            }
                        }
                        return;
                    }
                }
            }
        }

        // Case B: This piece IS the standalone `#id#` piece (plus optional trailing blanks) attached to a block in a preceding piece!
        let sole_block_id = body_children
            .first()
            .is_some_and(|c| matches!(c.sidecar, Some(BlockSidecar::BlockId { .. })))
            && body_children[1..]
                .iter()
                .all(|c| c.role == ElemRole::BlankLine);
        if sole_block_id {
            if let Some(group) = self.tree.peer_group_around(
                self.table,
                pieces.start,
                scope_depth,
                self.doc_span_end,
            ) {
                if group.anchored && group.bounds.start < win_bounds.start {
                    body_children.clear();
                    if let Some((o_start, o_rec)) = self.tree.piece_at(group.start_piece) {
                        let o_end = o_start + o_rec.piece_bytes();
                        let o_entry_d = o_rec
                            .entry_state()
                            .container_depth()
                            .min(scope_depth)
                            .min(seeds.len());
                        let outer_seeds = &seeds[..o_entry_d];
                        let mut o_win = TapeWalker::lower_window(
                            self.text,
                            self.table,
                            Some(self),
                            outer_seeds,
                            &[(Bounds::new(o_start, o_end), &o_rec.tape, &o_rec.aux)],
                            Bounds::new(o_start, o_end),
                            &[],
                        );
                        let anchor = self.resolve_attached_anchor(&group);
                        let ext =
                            Bounds::new(win_bounds.start, group.bounds.end.min(win_bounds.end));
                        if let Some(pf) = o_win.path_frames.get(scope_depth) {
                            let spec_opt = self.table.spec_of(pf.state.rule);
                            let bhooks = spec_opt.and_then(|s| s.block);
                            if let Some(wrap_fn) = bhooks.and_then(|b| b.wrap_shell) {
                                let mut shell =
                                    Node::new(wrap_fn(pf.state, !group.loose), Bounds::new(0, 0));
                                shell.anchor = anchor;
                                heads.push(PlanHead {
                                    shown: NodeHead {
                                        shell,
                                        slot: 0,
                                        closed: true,
                                        opener: None,
                                    },
                                    bounds: group.bounds,
                                    extent: ext,
                                    rule: None,
                                    is_frame: false,
                                    is_fenced: false,
                                });
                            } else {
                                let view = shell_lower_view(
                                    self.text,
                                    self.table,
                                    pf.aux,
                                    (ext, group.bounds),
                                    &pf.leaves,
                                    o_win.holes.as_slice(),
                                );
                                let (mut shell_kind, slot, closed_flag) =
                                    if let Some(shell_fn) = bhooks.and_then(|b| b.shell_of) {
                                        shell_fn(&view, pf.state, group.sealed)
                                    } else if let Some(sp) = spec_opt {
                                        ((sp.semantic.lower)(&view, pf.state, Vec::new()), 0, true)
                                    } else {
                                        return;
                                    };
                                let mut header_anc = anchor;
                                let mut attrs = pf.attached_attrs.clone();
                                for ch in &pf.children {
                                    if let Some(BlockSidecar::ContainerHeader {
                                        ref variant,
                                        collapsed,
                                        anchor: ref h_anc,
                                        attrs: ref h_at,
                                        ..
                                    }) = ch.sidecar
                                    {
                                        if let Kind::Callout {
                                            variant: ref mut v_dst,
                                            collapsed: ref mut c_dst,
                                            ..
                                        } = shell_kind
                                        {
                                            v_dst.clone_from(variant);
                                            *c_dst = collapsed;
                                        }
                                        if header_anc.is_none() && h_anc.is_some() {
                                            header_anc.clone_from(h_anc);
                                        }
                                        attrs.classes.extend(h_at.classes.iter().cloned());
                                        attrs.records.extend(h_at.records.iter().cloned());
                                    }
                                }
                                let mut shell = Node::new(shell_kind, Bounds::new(0, 0));
                                if bhooks.is_none_or(|b| (b.accepts_block_attrs)(pf.state)) {
                                    attach_attrs_to_node(&mut shell, header_anc, attrs);
                                }
                                heads.push(PlanHead {
                                    shown: NodeHead {
                                        shell,
                                        slot,
                                        closed: closed_flag,
                                        opener: None,
                                    },
                                    bounds: group.bounds,
                                    extent: ext,
                                    rule: Some(pf.state.rule),
                                    is_frame: false,
                                    is_fenced: false,
                                });
                            }
                        } else {
                            let mut depth_children = if scope_depth == 0 {
                                o_win.root_children
                            } else if let Some(parent_pf) =
                                o_win.path_frames.get_mut(scope_depth - 1)
                            {
                                core::mem::take(&mut parent_pf.children)
                            } else {
                                Vec::new()
                            };
                            let last_rule = depth_children
                                .iter()
                                .rev()
                                .find(|c| c.role != ElemRole::BlankLine)
                                .map(|c| c.rule);
                            let seq = assemble_block_sequence(
                                self.text,
                                self.table,
                                o_win.holes.as_slice(),
                                self.text.len_bytes(),
                                o_end,
                                &mut depth_children,
                                None,
                            );
                            if let Some(mut node) = seq.content.into_iter().next_back() {
                                node.anchor = anchor;
                                let (slot, _, _, _) = split_node_into_shell(&mut node);
                                node.span = Bounds::new(0, 0);
                                heads.push(PlanHead {
                                    shown: NodeHead {
                                        shell: node,
                                        slot,
                                        closed: true,
                                        opener: None,
                                    },
                                    bounds: group.bounds,
                                    extent: ext,
                                    rule: last_rule,
                                    is_frame: false,
                                    is_fenced: false,
                                });
                            }
                        }
                    }
                }
            }
        }
    }

    fn find_one_def_group(
        &self,
        piece_index: usize,
        scope_depth: usize,
    ) -> Option<ScopeWindowInfo> {
        self.tree
            .def_group_around(self.table, piece_index, scope_depth, self.doc_span_end)
    }

    fn find_row_start_byte(&self, from_piece: usize) -> usize {
        let Some((byte, _)) = self.tree.piece_at(from_piece) else {
            return 0;
        };
        let line_start = self.text.line_start_from(byte);
        let Some((_, p_start, rec)) = self.tree.piece_at_byte(line_start) else {
            return line_start;
        };
        for trec in &rec.tape {
            if trec.tag == RecTag::ENTER
                && self
                    .table
                    .spec_of(RuleId(trec.rule_or_depth))
                    .and_then(|s| s.block)
                    .is_some_and(|b| {
                        matches!(
                            (b.peer_kind)(ElemState {
                                rule: RuleId(trec.rule_or_depth),
                                ..ElemState::default()
                            }),
                            BlockPeerKind::TableRow { .. }
                        )
                    })
            {
                return p_start + (trec.rel_start as usize);
            }
        }
        p_start
    }

    fn find_row_end_byte(&self, from_piece: usize) -> usize {
        let Some((byte, _)) = self.tree.piece_at(from_piece) else {
            return self.doc_span_end;
        };
        let line_end = self.text.next_line_end(byte).min(self.text.len_bytes());
        strip_line_end(self.text, Bounds::new(byte, line_end))
    }

    /// Projects both skeleton [`Plan`] and fused [`Token`]s for `pieces` in `O(log B + part)`.
    pub(crate) fn read(&self, pieces: Range<usize>) -> Option<(Plan, Vec<Token>)> {
        let part = PartSlice {
            pieces,
            sub_bounds: None,
        };
        let plan = self.plan_part(part.clone(), true)?;
        let tokens = self.tokens_of_part(&part, &plan)?;
        Some((plan, tokens))
    }

    pub(crate) fn tokens_in_part(&self, part: &PartSlice) -> Option<Vec<Token>> {
        let plan = self.plan_part(part.clone(), true)?;
        self.tokens_of_part(part, &plan)
    }

    fn collect_raw_tokens(
        &self,
        part: &PartSlice,
        plan_heads: Option<&[PlanHead]>,
    ) -> Option<(Vec<RawTok>, Vec<FrameSlot>)> {
        let pieces = &part.pieces;
        let (mut cur_base, first_rec) = self.tree.piece_at(pieces.start)?;
        let mut raw_toks: Vec<RawTok> = Vec::new();
        let mut frames: Vec<FrameSlot> = Vec::new();
        let mut open_frames: Vec<usize> = Vec::new();
        let mut next_unit: u32 = 1;

        let entry = first_rec.entry_state();
        let mut next_seed_head = 0usize;
        for &(c_st, _) in entry.containers.iter() {
            let head_idx = plan_heads.and_then(|heads| {
                heads[next_seed_head..]
                    .iter()
                    .position(|h| {
                        h.rule == Some(c_st.rule) && h.is_fenced && h.shown.opener.is_none()
                    })
                    .map(|rel| {
                        let abs = next_seed_head + rel;
                        next_seed_head = abs + 1;
                        narrow(abs)
                    })
            });
            let fid = frames.len();
            frames.push(FrameSlot {
                unit: next_unit,
                rule: c_st.rule,
                opened_before: true,
                closes_after: true,
                is_fenced_head: head_idx,
            });
            next_unit += 1;
            open_frames.push(fid);
        }
        if let Some((l_st, _)) = entry.tape_leaf() {
            let head_idx = plan_heads.and_then(|heads| {
                heads[next_seed_head..]
                    .iter()
                    .position(|h| {
                        h.rule == Some(l_st.rule) && h.is_fenced && h.shown.opener.is_none()
                    })
                    .map(|rel| {
                        let abs = next_seed_head + rel;
                        next_seed_head = abs + 1;
                        narrow(abs)
                    })
            });
            let fid = frames.len();
            frames.push(FrameSlot {
                unit: next_unit,
                rule: l_st.rule,
                opened_before: true,
                closes_after: true,
                is_fenced_head: head_idx,
            });
            next_unit += 1;
            open_frames.push(fid);
        } else if let Some(st_fb) = entry.inline_slice_state() {
            let fid = frames.len();
            frames.push(FrameSlot {
                unit: next_unit,
                rule: st_fb.rule,
                opened_before: true,
                closes_after: true,
                is_fenced_head: None,
            });
            next_unit += 1;
            open_frames.push(fid);
        }
        if let Some((is_head, _)) = entry.row_slice_info(self.table) {
            if let Some(row_spec) = self.table.rules_in(Phase::FlowLeaf).iter().find(|sp| {
                sp.block.is_some_and(|b| {
                    matches!(
                        (b.peer_kind)(ElemState {
                            rule: sp.id,
                            flag: u16::from(is_head),
                            ..ElemState::default()
                        }),
                        BlockPeerKind::TableRow { .. }
                    )
                })
            }) {
                let fid = frames.len();
                frames.push(FrameSlot {
                    unit: next_unit,
                    rule: row_spec.id,
                    opened_before: true,
                    closes_after: true,
                    is_fenced_head: None,
                });
                next_unit += 1;
                open_frames.push(fid);
            }
            if entry.mid_cell_slice() {
                if let Some(cell_spec) = self.table.rules_in(Phase::FlowLeaf).iter().find(|sp| {
                    sp.block.is_some_and(|b| {
                        (b.peer_kind)(ElemState {
                            rule: sp.id,
                            ..ElemState::default()
                        }) == BlockPeerKind::TableCell
                    })
                }) {
                    let fid = frames.len();
                    frames.push(FrameSlot {
                        unit: next_unit,
                        rule: cell_spec.id,
                        opened_before: true,
                        closes_after: true,
                        is_fenced_head: None,
                    });
                    next_unit += 1;
                    open_frames.push(fid);
                }
            }
        }

        // Lazily materialize cross-piece inline frames open at `pieces.start` from the
        // `O(log B)` `InlineFrames` summary, uncovering outer frames strictly as `EXIT`s unwind.
        let block_frame_floor = open_frames.len();
        let mut rem_inherited_inline = self
            .tree
            .tile_of(pieces.start)
            .and_then(|t| self.tree.tile_pieces(t))
            .map_or(0, |tp| self.tree.inline_open_before(tp.start, pieces.start));
        let seed_inherited = |frames: &mut Vec<FrameSlot>,
                              open_frames: &mut Vec<usize>,
                              next_unit: &mut u32,
                              rem: &mut usize| {
            if open_frames.len() == block_frame_floor && *rem > 0 {
                *rem -= 1;
                let fid = frames.len();
                frames.push(FrameSlot {
                    unit: *next_unit,
                    rule: RuleId(0),
                    opened_before: true,
                    closes_after: true,
                    is_fenced_head: None,
                });
                *next_unit += 1;
                open_frames.push(fid);
            }
        };
        seed_inherited(
            &mut frames,
            &mut open_frames,
            &mut next_unit,
            &mut rem_inherited_inline,
        );

        let push_raw = |raw_toks: &mut Vec<RawTok>,
                        b: Bounds,
                        tag: RecTag,
                        flag: u8,
                        rule_or_depth: u16,
                        cur_unit: u32,
                        table: &PhaseTable| {
            if b.start >= b.end {
                return;
            }
            let fusable = tag == RecTag::CONTENT
                || ((tag == RecTag::SPACE
                    || tag == RecTag::LITERAL
                    || tag.as_delimiter().is_some())
                    && (flag & SPLIT_CONT_LEAF) != 0);
            let eff_rule = if tag == RecTag::CONTENT {
                0
            } else {
                rule_or_depth
            };
            if fusable {
                if let Some(prev) = raw_toks.last_mut() {
                    let prev_eff = if prev.tag == RecTag::CONTENT {
                        0
                    } else {
                        prev.rule_or_depth
                    };
                    if prev.bounds.end == b.start && prev.tag == tag && prev_eff == eff_rule {
                        prev.bounds.end = b.end;
                        return;
                    }
                }
            }
            let spec_opt = (rule_or_depth != 0)
                .then(|| table.spec_of(RuleId(rule_or_depth)))
                .flatten();
            let is_block_rule = spec_opt.is_some_and(|s| {
                matches!(
                    s.phase,
                    Phase::Envelope | Phase::Container | Phase::FlowLeaf | Phase::ContentDef
                )
            });
            let is_fence_rule = spec_opt.and_then(|s| s.block).is_some_and(|bh| {
                matches!(
                    (bh.peer_kind)(ElemState {
                        rule: RuleId(rule_or_depth),
                        ..ElemState::default()
                    }),
                    BlockPeerKind::FencedBox { .. } | BlockPeerKind::RawLines { .. }
                ) || matches!(spec_opt.map(|s| s.semantic.role), Some(ElemRole::Metadata))
            });
            raw_toks.push(RawTok {
                bounds: b,
                tag,
                lone_delim: (flag & LONE_DELIM_LEAF) != 0,
                rule_or_depth,
                is_block_rule,
                is_fence_rule,
                unit: cur_unit,
            });
        };

        if pieces.len() == 1 {
            if let Some(sb) = part.sub_bounds {
                if let Some(trec) = first_rec.tape.first() {
                    let cur_u = open_frames.last().map_or(0, |&f_idx| frames[f_idx].unit);
                    push_raw(
                        &mut raw_toks,
                        sb,
                        trec.tag,
                        trec.flag,
                        trec.rule_or_depth,
                        cur_u,
                        self.table,
                    );
                }
                return Some((raw_toks, frames));
            }
        }

        for (off, rec) in self
            .tree
            .records(pieces.start)
            .take(pieces.len())
            .enumerate()
        {
            let p_bytes = rec.piece_bytes();
            if let Some(sb) = part.sub_bounds {
                if off == 0 && sb.start > cur_base {
                    if let Some(trec) = rec.tape.first() {
                        let cur_u = open_frames.last().map_or(0, |&f_idx| frames[f_idx].unit);
                        push_raw(
                            &mut raw_toks,
                            Bounds::new(sb.start, cur_base + p_bytes),
                            trec.tag,
                            trec.flag,
                            trec.rule_or_depth,
                            cur_u,
                            self.table,
                        );
                    }
                    cur_base += p_bytes;
                    continue;
                }
                if off + 1 == pieces.len() && sb.end < cur_base + p_bytes {
                    if let Some(trec) = rec.tape.first() {
                        let cur_u = open_frames.last().map_or(0, |&f_idx| frames[f_idx].unit);
                        push_raw(
                            &mut raw_toks,
                            Bounds::new(cur_base, sb.end),
                            trec.tag,
                            trec.flag,
                            trec.rule_or_depth,
                            cur_u,
                            self.table,
                        );
                    }
                    cur_base += p_bytes;
                    continue;
                }
            }
            let mut pos = 0usize;

            for trec in &rec.tape {
                if trec.tag == RecTag::ENTER {
                    let rule = RuleId(trec.rule_or_depth);
                    let enter_at = cur_base + trec.rel_start as usize;
                    let head_idx = plan_heads.and_then(|heads| {
                        heads
                            .iter()
                            .enumerate()
                            .rev()
                            .find(|(i, h)| {
                                let claimed = open_frames
                                    .iter()
                                    .any(|&f| frames[f].is_fenced_head == Some(narrow(*i)));
                                !claimed
                                    && h.rule == Some(rule)
                                    && h.is_fenced
                                    && h.shown.opener.is_some()
                                    && h.bounds.start >= enter_at
                                    && enter_at <= h.extent.end
                            })
                            .map(|(i, _)| narrow(i))
                    });
                    let fid = frames.len();
                    frames.push(FrameSlot {
                        unit: next_unit,
                        rule,
                        opened_before: false,
                        closes_after: true,
                        is_fenced_head: head_idx,
                    });
                    next_unit += 1;
                    open_frames.push(fid);
                    continue;
                }
                if trec.tag == RecTag::EXIT {
                    if (trec.flag & EXIT_BEFORE_PIECE) != 0 {
                        if let Some(fid) = open_frames.pop() {
                            frames[fid].closes_after = false;
                            if frames[fid].rule == RuleId(0) {
                                frames[fid].rule = RuleId(trec.rule_or_depth);
                            }
                            seed_inherited(
                                &mut frames,
                                &mut open_frames,
                                &mut next_unit,
                                &mut rem_inherited_inline,
                            );
                        }
                        continue;
                    }
                    let re = (trec.rel_end as usize).min(p_bytes);
                    if pos < re {
                        let cur_u = open_frames.last().map_or(0, |&f_idx| frames[f_idx].unit);
                        push_raw(
                            &mut raw_toks,
                            Bounds::new(cur_base + pos, cur_base + re),
                            RecTag::SPACE,
                            0,
                            0,
                            cur_u,
                            self.table,
                        );
                        pos = re;
                    }
                    if let Some(fid) = open_frames.pop() {
                        frames[fid].closes_after = false;
                        if frames[fid].rule == RuleId(0) {
                            frames[fid].rule = RuleId(trec.rule_or_depth);
                        }
                        seed_inherited(
                            &mut frames,
                            &mut open_frames,
                            &mut next_unit,
                            &mut rem_inherited_inline,
                        );
                    }
                    continue;
                }
                if trec.tag == RecTag::HOST {
                    continue;
                }
                let rs = (trec.rel_start as usize).min(p_bytes);
                let re = (trec.rel_end as usize).min(p_bytes);
                if rs >= re {
                    continue;
                }
                let cur_u = open_frames.last().map_or(0, |&f_idx| frames[f_idx].unit);
                if pos < rs {
                    push_raw(
                        &mut raw_toks,
                        Bounds::new(cur_base + pos, cur_base + rs),
                        RecTag::SPACE,
                        0,
                        0,
                        cur_u,
                        self.table,
                    );
                    pos = rs;
                }
                if pos < re {
                    push_raw(
                        &mut raw_toks,
                        Bounds::new(cur_base + pos, cur_base + re),
                        trec.tag,
                        trec.flag,
                        trec.rule_or_depth,
                        cur_u,
                        self.table,
                    );
                    pos = re;
                }
            }
            if pos < p_bytes {
                let cur_u = open_frames.last().map_or(0, |&f_idx| frames[f_idx].unit);
                push_raw(
                    &mut raw_toks,
                    Bounds::new(cur_base + pos, cur_base + p_bytes),
                    RecTag::SPACE,
                    0,
                    0,
                    cur_u,
                    self.table,
                );
            }
            cur_base += p_bytes;
        }

        Some((raw_toks, frames))
    }

    fn pair_unit_delimiters(
        &self,
        pieces: &Range<usize>,
        raw_toks: &[RawTok],
        frames: &[FrameSlot],
        unit_lists: Vec<Vec<usize>>,
        html_blocks: Option<&[bool]>,
        tokens: &mut [Token],
    ) {
        for (slot_idx, list) in unit_lists.into_iter().enumerate() {
            if list.is_empty() {
                continue;
            }
            let Some(f_slot) = frames.get(slot_idx) else {
                continue;
            };
            {
                let mut str_opens: Vec<usize> = Vec::new();
                for &i in &list {
                    if raw_toks[i].rule_or_depth == 0 && !raw_toks[i].lone_delim {
                        if let Some((r, MarkState::Paired)) = raw_toks[i].tag.as_delimiter() {
                            match r {
                                MarkRole::Open => str_opens.push(i),
                                MarkRole::Close => {
                                    if let Some(so) = str_opens.pop() {
                                        tokens[so].class = mark(
                                            MarkRole::Open,
                                            MarkState::Paired,
                                            Some(Partner::Local(narrow_wide(i))),
                                        );
                                        tokens[i].class = mark(
                                            MarkRole::Close,
                                            MarkState::Paired,
                                            Some(Partner::Local(narrow_wide(so))),
                                        );
                                    } else if f_slot.opened_before {
                                        tokens[i].class = mark(
                                            MarkRole::Close,
                                            MarkState::Paired,
                                            Some(Partner::Apart),
                                        );
                                    }
                                }
                                MarkRole::Inner => {}
                            }
                        }
                    }
                }
                if f_slot.closes_after {
                    for so in str_opens {
                        tokens[so].class =
                            mark(MarkRole::Open, MarkState::Paired, Some(Partner::Apart));
                    }
                }
            }
            let in_one_html_block = html_blocks.is_some_and(|hb| {
                list.iter().all(|&i| {
                    matches!(tokens[i].owner, TokenOwner::Node(n) if hb.get(n as usize).copied().unwrap_or(false))
                })
            });
            let open_tok = (!f_slot.opened_before)
                .then(|| {
                    list.iter().copied().find(|&i| {
                        raw_toks[i].rule_or_depth != 0
                            && !raw_toks[i].lone_delim
                            && raw_toks[i]
                                .tag
                                .as_delimiter()
                                .is_some_and(|(r, _)| r == MarkRole::Open)
                            && (f_slot.rule == RuleId(0)
                                || raw_toks[i].rule_or_depth == f_slot.rule.0)
                    })
                })
                .flatten();
            let close_tok = list.iter().rev().copied().find(|&i| {
                raw_toks[i].rule_or_depth != 0
                    && !raw_toks[i].lone_delim
                    && raw_toks[i]
                        .tag
                        .as_delimiter()
                        .is_some_and(|(r, s)| r == MarkRole::Close && s == MarkState::Paired)
                    && (f_slot.rule == RuleId(0) || raw_toks[i].rule_or_depth == f_slot.rule.0)
            });

            let html_multiline = in_one_html_block
                && open_tok.zip(close_tok).is_some_and(|(o_idx, c_idx)| {
                    self.text
                        .slice_str(Bounds::new(
                            raw_toks[o_idx].bounds.start,
                            raw_toks[c_idx].bounds.end,
                        ))
                        .contains(['\n', '\r'])
                });
            if in_one_html_block && (close_tok.is_none() || html_multiline) {
                for &at in &list {
                    tokens[at].class = Class::Content;
                }
                continue;
            }

            match (open_tok, close_tok) {
                (Some(o_idx), Some(c_idx)) if o_idx < c_idx => {
                    tokens[o_idx].class = mark(
                        MarkRole::Open,
                        MarkState::Paired,
                        Some(Partner::Local(narrow_wide(c_idx))),
                    );
                    tokens[c_idx].class = mark(
                        MarkRole::Close,
                        MarkState::Paired,
                        Some(Partner::Local(narrow_wide(o_idx))),
                    );
                }
                (Some(o_idx), None) if f_slot.closes_after => {
                    let paired_open = raw_toks[o_idx]
                        .tag
                        .as_delimiter()
                        .is_some_and(|(_, s)| s == MarkState::Paired);
                    let has_far_close = if !raw_toks[o_idx].is_block_rule {
                        true
                    } else if let Some(tp) = self
                        .tree
                        .tile_of(pieces.start)
                        .and_then(|t| self.tree.tile_pieces(t))
                    {
                        tp.end > pieces.end
                            && self.tree.piece_item(tp.end - 1).is_some_and(|tail_rec| {
                                tail_rec.tape.iter().any(|tr| {
                                    tr.rule_or_depth == raw_toks[o_idx].rule_or_depth
                                        && tr.tag
                                            == RecTag::delimiter(MarkRole::Close, MarkState::Paired)
                                })
                            })
                    } else {
                        false
                    };
                    if paired_open && has_far_close {
                        tokens[o_idx].class =
                            mark(MarkRole::Open, MarkState::Paired, Some(Partner::Apart));
                    }
                }
                (None, Some(c_idx)) if f_slot.opened_before => {
                    tokens[c_idx].class =
                        mark(MarkRole::Close, MarkState::Paired, Some(Partner::Apart));
                }
                _ => {}
            }
        }
    }

    /// Computes `(bounds, class)` tokens of `piece_idx` in `O(log B + piece)` without lowering
    /// ancestor inline AST nodes when `piece_idx` contains no block/raw-leaf delimiter rules.
    fn piece_fast_tokens(&self, piece_idx: usize) -> Option<Vec<Token>> {
        let span = piece_idx..piece_idx + 1;
        let part = PartSlice {
            pieces: span.clone(),
            sub_bounds: None,
        };
        let (raw_toks, frames) = self.collect_raw_tokens(&part, None)?;
        let has_block_delim = raw_toks
            .iter()
            .any(|rt| rt.is_block_rule && rt.tag.as_delimiter().is_some());
        if has_block_delim {
            return None;
        }
        let has_raw_frame = frames.iter().any(|f| {
            f.rule != RuleId(0)
                && self
                    .table
                    .spec_of(f.rule)
                    .and_then(|s| s.block)
                    .is_some_and(|b| {
                        matches!(
                            (b.peer_kind)(ElemState {
                                rule: f.rule,
                                ..ElemState::default()
                            }),
                            BlockPeerKind::RawLines { .. } | BlockPeerKind::FencedBox { .. }
                        )
                    })
        });
        if has_raw_frame {
            return None;
        }
        let mut tokens: Vec<Token> = Vec::with_capacity(raw_toks.len());
        let mut unit_lists: Vec<Vec<usize>> = vec![Vec::new(); frames.len()];
        for (tok_idx, rt) in raw_toks.iter().enumerate() {
            let class = if rt.tag == RecTag::CONTENT {
                Class::Content
            } else if rt.tag == RecTag::PREFIX {
                Class::Prefix
            } else if rt.tag == RecTag::SPACE {
                Class::Space
            } else if rt.tag == RecTag::LITERAL {
                Class::Literal
            } else if let Some((role, mstate)) = rt.tag.as_delimiter() {
                if rt.unit > 0 && mstate == MarkState::Paired {
                    if let Some(slot_list) = unit_lists.get_mut((rt.unit - 1) as usize) {
                        slot_list.push(tok_idx);
                    }
                }
                mark(role, mstate, None)
            } else {
                Class::Space
            };
            tokens.push(Token {
                bounds: rt.bounds,
                class,
                owner: TokenOwner::Tile,
            });
        }
        self.pair_unit_delimiters(&span, &raw_toks, &frames, unit_lists, None, &mut tokens);
        Some(tokens)
    }

    #[allow(clippy::too_many_lines)]
    fn tokens_of_part(&self, part: &PartSlice, plan: &Plan) -> Option<Vec<Token>> {
        enum FlatStep<'b> {
            Enter(&'b Node),
            Leave(usize),
        }

        // 1. Pre-order flatten `plan.nodes` to assign `TokenOwner::Node(ordinal)` and detect `Kind::Text` / `Kind::HtmlBlock`.
        let mut flat: Vec<(Bounds, usize, Bounds)> = Vec::new();
        let mut texts: Vec<bool> = Vec::new();
        let mut html_blocks: Vec<bool> = Vec::new();
        let mut stack_visit: Vec<FlatStep<'_>> =
            plan.nodes.iter().rev().map(FlatStep::Enter).collect();
        while let Some(step) = stack_visit.pop() {
            match step {
                FlatStep::Enter(node) => {
                    stack_visit.push(FlatStep::Leave(flat.len()));
                    flat.push((node.span, 0, node.span));
                    texts.push(matches!(node.kind, Kind::Text { .. }));
                    html_blocks.push(matches!(node.kind, Kind::HtmlBlock { .. }));
                    stack_visit.extend(node.owned().into_iter().rev().map(FlatStep::Enter));
                }
                FlatStep::Leave(at) => {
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

        // 2. Walk piece tapes across `part`, collecting fused raw leaves and per-frame delimiter slots.
        let (raw_toks, frames) = self.collect_raw_tokens(part, Some(&plan.heads))?;

        // 3. Assign `TokenOwner` and initial `Class`, collecting paired delimiters per `unit` and container fences!
        let mut tokens: Vec<Token> = Vec::with_capacity(raw_toks.len());
        let mut open_nodes: Vec<usize> = Vec::new();
        let mut next_node = 0usize;
        let mut unit_lists: Vec<Vec<usize>> = vec![Vec::new(); frames.len()];
        let mut fences: BTreeMap<u16, Vec<usize>> = BTreeMap::new();

        for (tok_idx, rt) in raw_toks.iter().enumerate() {
            let bounds = rt.bounds;
            while open_nodes
                .last()
                .is_some_and(|&at| flat[at].2.end <= bounds.start)
            {
                open_nodes.pop();
            }
            while next_node < flat.len() && flat[next_node].2.start <= bounds.start {
                if open_nodes.last().is_some_and(|&at| next_node >= flat[at].1) {
                    break;
                }
                if flat[next_node].2.end <= bounds.start {
                    next_node = flat[next_node].1;
                } else {
                    open_nodes.push(next_node);
                    next_node += 1;
                }
            }

            let within = open_nodes
                .iter()
                .rev()
                .find(|&&at| holds(flat[at].0, bounds))
                .copied();
            let node_owner = within.map(|at| TokenOwner::Node(narrow_wide(at)));
            let inner_head = |fits: &dyn Fn(&PlanHead) -> bool| -> Option<u16> {
                plan.heads
                    .iter()
                    .enumerate()
                    .rev()
                    .find(|(_, h)| holds(h.extent, bounds) && fits(h))
                    .map(|(i, _)| narrow(i))
            };

            let prefix_owner = if rt.tag == RecTag::PREFIX {
                let frame_heads: Vec<u16> = plan
                    .heads
                    .iter()
                    .enumerate()
                    .filter(|(_, h)| {
                        h.is_frame && holds(Bounds::new(h.extent.start, plan.bounds.end), bounds)
                    })
                    .map(|(i, _)| narrow(i))
                    .collect();
                frame_heads
                    .get(rt.rule_or_depth as usize)
                    .copied()
                    .or_else(|| {
                        node_owner
                            .is_none()
                            .then(|| frame_heads.last().copied())
                            .flatten()
                    })
                    .map(TokenOwner::Container)
            } else {
                None
            };

            let owner = prefix_owner
                .or(node_owner)
                .or_else(|| inner_head(&|_| true).map(TokenOwner::Container))
                .unwrap_or(TokenOwner::Tile);

            let refused_in_text = rt.is_block_rule && within.is_some_and(|at| texts[at]);
            let in_html_block_node = within.is_some_and(|at| html_blocks[at]);
            let in_html_block_head = node_owner.is_none()
                && inner_head(&|h| matches!(h.shown.shell.kind, Kind::HtmlBlock { .. })).is_some();

            let class = if rt.tag == RecTag::CONTENT {
                Class::Content
            } else if rt.tag == RecTag::PREFIX {
                Class::Prefix
            } else if rt.tag == RecTag::SPACE {
                Class::Space
            } else if rt.tag == RecTag::LITERAL {
                Class::Literal
            } else if let Some((role, mstate)) = rt.tag.as_delimiter() {
                if refused_in_text {
                    Class::Literal
                } else if in_html_block_head {
                    Class::Content
                } else {
                    let fence_head = if (mstate == MarkState::Paired
                        || mstate == MarkState::Unclosed)
                        && node_owner.is_none()
                        && rt.is_fence_rule
                    {
                        rt.unit
                            .checked_sub(1)
                            .and_then(|u| frames.get(u as usize))
                            .filter(|f_slot| f_slot.rule == RuleId(rt.rule_or_depth))
                            .and_then(|f_slot| f_slot.is_fenced_head)
                            .or_else(|| {
                                inner_head(&|h| {
                                    h.is_fenced && h.rule == Some(RuleId(rt.rule_or_depth))
                                })
                            })
                    } else {
                        None
                    };
                    if let Some(h_idx) = fence_head {
                        fences.entry(h_idx).or_default().push(tok_idx);
                    } else if rt.unit > 0
                        && (mstate == MarkState::Paired
                            || (mstate == MarkState::Unclosed
                                && (rt.is_fence_rule || in_html_block_node)))
                    {
                        if let Some(slot_list) = unit_lists.get_mut((rt.unit - 1) as usize) {
                            slot_list.push(tok_idx);
                        }
                    }
                    mark(role, mstate, None)
                }
            } else {
                Class::Space
            };

            tokens.push(Token {
                bounds,
                class,
                owner,
            });
        }

        // 4. Pair up outer `(Open, Close)` delimiters inside each `unit` without overwriting L3 roles.
        self.pair_unit_delimiters(
            &part.pieces,
            &raw_toks,
            &frames,
            unit_lists,
            Some(&html_blocks),
            &mut tokens,
        );

        // 5. Pair up container fences (`Partner::Local` vs `Partner::Container(head)`).
        for (head_idx, list) in fences {
            let head = &plan.heads[usize::from(head_idx)];
            let first = list[0];
            let close = list[list.len() - 1];
            for &at in &list {
                tokens[at].owner = TokenOwner::Container(head_idx);
            }
            if list.len() == 1 {
                let role = if head.shown.opener.is_some() {
                    MarkRole::Open
                } else {
                    MarkRole::Close
                };
                tokens[first].class = if matches!(head.shown.shell.kind, Kind::HtmlBlock { .. }) {
                    Class::Content
                } else if head.shown.closed {
                    mark(role, MarkState::Paired, Some(Partner::Container(head_idx)))
                } else {
                    mark(MarkRole::Open, MarkState::Unclosed, None)
                };
            } else {
                tokens[first].class = mark(
                    MarkRole::Open,
                    MarkState::Paired,
                    Some(Partner::Local(narrow_wide(close))),
                );
                for &at in &list[1..list.len() - 1] {
                    tokens[at].class = mark(MarkRole::Inner, MarkState::Paired, None);
                }
                tokens[close].class = mark(
                    MarkRole::Close,
                    MarkState::Paired,
                    Some(Partner::Local(narrow_wide(first))),
                );
            }
        }

        // 6. Coalesce any adjacent `Class::Content` tokens sharing `owner` (e.g. demoted HtmlBlock markers),
        // remapping `Partner::Local` indices if any merge occurred.
        let mut need_coalesce = false;
        for pair in tokens.windows(2) {
            if pair[0].class == Class::Content
                && pair[1].class == Class::Content
                && pair[0].owner == pair[1].owner
                && pair[0].bounds.end == pair[1].bounds.start
            {
                need_coalesce = true;
                break;
            }
        }
        if need_coalesce {
            let mut remap = vec![0u32; tokens.len()];
            let mut coalesced: Vec<Token> = Vec::with_capacity(tokens.len());
            for (old_idx, tok) in tokens.into_iter().enumerate() {
                if tok.class == Class::Content {
                    if let Some(prev) = coalesced.last_mut() {
                        if prev.class == Class::Content
                            && prev.owner == tok.owner
                            && prev.bounds.end == tok.bounds.start
                        {
                            prev.bounds.end = tok.bounds.end;
                            remap[old_idx] = narrow_wide(coalesced.len() - 1);
                            continue;
                        }
                    }
                }
                remap[old_idx] = narrow_wide(coalesced.len());
                coalesced.push(tok);
            }
            for tok in &mut coalesced {
                if let Class::Delimiter(Mark {
                    partner: Some(Partner::Local(ref mut aim)),
                    ..
                }) = tok.class
                {
                    if let Some(&mapped) = remap.get(*aim as usize) {
                        *aim = mapped;
                    }
                }
            }
            tokens = coalesced;
        }

        Some(tokens)
    }

    /// Resolves the partner `(tile_index, token_index)` of `token` in `tile` in `O(log B + piece)`.
    pub(crate) fn partner_of(&self, tile: usize, token: u32) -> Option<(usize, u32)> {
        let tile_pieces = self.pieces(tile)?;
        let (piece_idx, start_ord) = self
            .tree
            .piece_of_token_in_tile(tile_pieces.clone(), token as usize)?;
        let local_at = (token as usize).checked_sub(start_ord)?;
        let (plan_opt, list) = if let Some(fast) = self.piece_fast_tokens(piece_idx) {
            (None, fast)
        } else {
            let (plan, full) = self.read(piece_idx..piece_idx + 1)?;
            (Some(plan), full)
        };
        let tok = list.get(local_at)?;
        let Class::Delimiter(found) = tok.class else {
            return None;
        };
        match found.partner? {
            Partner::Local(other) => Some((tile, narrow_wide(start_ord + other as usize))),
            Partner::Container(head_idx) => {
                let plan = match plan_opt {
                    Some(p) => p,
                    None => self.read(piece_idx..piece_idx + 1)?.0,
                };
                let head = plan.heads.get(usize::from(head_idx))?;
                let aim_byte = match found.role {
                    MarkRole::Open => head.bounds.end.checked_sub(1)?,
                    MarkRole::Close => head.bounds.start,
                    MarkRole::Inner => return None,
                };
                let (far_piece, _, _) = self.tree.piece_at_byte(aim_byte)?;
                let far_tile = self.tree.tile_of(far_piece)?;
                let far_tile_pieces = self.pieces(far_tile)?;
                let far_base = self.tree.tokens_before_in_tile(far_tile_pieces, far_piece);
                let (far_plan, far_list) = self.read(far_piece..far_piece + 1)?;
                let want_disc = core::mem::discriminant(&head.shown.shell.kind);
                far_list
                    .iter()
                    .position(|cand| match cand.class {
                        Class::Delimiter(Mark {
                            role,
                            partner: Some(Partner::Container(fh)),
                            ..
                        }) => {
                            let mate = &far_plan.heads[usize::from(fh)];
                            role != found.role
                                && mate.bounds == head.bounds
                                && core::mem::discriminant(&mate.shown.shell.kind) == want_disc
                        }
                        _ => false,
                    })
                    .map(|idx| (far_tile, narrow_wide(far_base + idx)))
            }
            Partner::Apart => {
                let (p_start, rec) = self.tree.piece_at(piece_idx)?;
                let host_opt = rec.hosts.iter().find(|h| {
                    let hb = Bounds::new(
                        p_start + h.slot.rel_bounds.start,
                        p_start + h.slot.rel_bounds.end,
                    );
                    hb.start <= tok.bounds.start && tok.bounds.end <= hb.end
                });
                let Some(host) = host_opt else {
                    let far_piece = match found.role {
                        MarkRole::Open => tile_pieces.end.checked_sub(1)?,
                        MarkRole::Close => tile_pieces.start,
                        MarkRole::Inner => return None,
                    };
                    if far_piece == piece_idx {
                        return None;
                    }
                    let (far_p_start, far_rec) = self.tree.piece_at(far_piece)?;
                    let far_base = self.tree.tokens_before_in_tile(tile_pieces, far_piece);
                    let far_list = match self.piece_fast_tokens(far_piece) {
                        Some(fast) => fast,
                        None => self.read(far_piece..far_piece + 1)?.1,
                    };
                    let is_outside_far_hosts = |b: Bounds| -> bool {
                        !far_rec.hosts.iter().any(|fh| {
                            let hb = Bounds::new(
                                far_p_start + fh.slot.rel_bounds.start,
                                far_p_start + fh.slot.rel_bounds.end,
                            );
                            hb.start <= b.start && b.end <= hb.end
                        })
                    };
                    let far_local = if found.role == MarkRole::Open {
                        far_list.iter().rposition(|cand| {
                            is_outside_far_hosts(cand.bounds)
                                && matches!(
                                    cand.class,
                                    Class::Delimiter(Mark {
                                        role: MarkRole::Close,
                                        state: MarkState::Paired,
                                        partner: Some(Partner::Apart),
                                    })
                                )
                        })?
                    } else {
                        far_list.iter().position(|cand| {
                            is_outside_far_hosts(cand.bounds)
                                && matches!(
                                    cand.class,
                                    Class::Delimiter(Mark {
                                        role: MarkRole::Open,
                                        state: MarkState::Paired,
                                        partner: Some(Partner::Apart),
                                    })
                                )
                        })?
                    };
                    return Some((tile, narrow_wide(far_base + far_local)));
                };
                let host_bounds = Bounds::new(
                    p_start + host.slot.rel_bounds.start,
                    p_start + host.slot.rel_bounds.end,
                );
                let own_paired_ord = count_inline_paired_before(&list, local_at, host_bounds);
                if let Some(cp) = host
                    .cache
                    .cross_peers
                    .iter()
                    .find(|c| c.local_tok_ord as usize == own_paired_ord)
                {
                    let far_order = *self.relations.owner_order(cp.far_owner)?;
                    let (far_piece, far_p_start, far_rec) =
                        self.tree.piece_at_order_key(far_order)?;
                    if !tile_pieces.contains(&far_piece) {
                        return None;
                    }
                    let far_host = if far_piece < piece_idx {
                        far_rec.hosts.last()?
                    } else {
                        far_rec.hosts.first()?
                    };
                    let far_host_bounds = Bounds::new(
                        far_p_start + far_host.slot.rel_bounds.start,
                        far_p_start + far_host.slot.rel_bounds.end,
                    );
                    let far_base = self.tree.tokens_before_in_tile(tile_pieces, far_piece);
                    let far_list = match self.piece_fast_tokens(far_piece) {
                        Some(fast) => fast,
                        None => self.read(far_piece..far_piece + 1)?.1,
                    };
                    let far_tok = far_host
                        .cache
                        .cross_peers
                        .iter()
                        .find(|fc| {
                            fc.far_owner == rec.owner_id
                                && fc.is_open != cp.is_open
                                && fc.pair_id == cp.pair_id
                        })?
                        .local_tok_ord as usize;
                    let far_local = find_nth_inline_paired(&far_list, far_tok, far_host_bounds)
                        .or_else(|| {
                            far_list.iter().position(|t| {
                                matches!(
                                    t.class,
                                    Class::Delimiter(Mark {
                                        role,
                                        partner: Some(Partner::Apart),
                                        ..
                                    }) if role != found.role
                                )
                            })
                        })?;
                    return Some((tile, narrow_wide(far_base + far_local)));
                }
                None
            }
        }
    }

    /// Resolves `(partner_tile, partner_token)` for the delimiter at `offset` in `tile` in `O(log B + piece)`.
    pub(crate) fn partner_at(&self, tile: usize, offset: usize) -> Option<(usize, Token)> {
        let tile_pieces = self.pieces(tile)?;
        let (piece_idx, _, _) = self.tree.piece_at_byte(offset)?;
        if !tile_pieces.contains(&piece_idx) {
            return None;
        }
        let list = match self.piece_fast_tokens(piece_idx) {
            Some(fast) => fast,
            None => self.read(piece_idx..piece_idx + 1)?.1,
        };
        let local_at = list
            .iter()
            .position(|t| t.bounds.start <= offset && offset < t.bounds.end)?;
        if !matches!(
            list[local_at].class,
            Class::Delimiter(Mark {
                partner: Some(_),
                ..
            })
        ) {
            return None;
        }
        let start_ord = self.tree.tokens_before_in_tile(tile_pieces, piece_idx);
        let (far_tile, far_tok_ord) = self.partner_of(tile, narrow_wide(start_ord + local_at))?;
        let far_tile_pieces = self.pieces(far_tile)?;
        let (far_piece, far_start_ord) = self
            .tree
            .piece_of_token_in_tile(far_tile_pieces, far_tok_ord as usize)?;
        let (_, far_list) = self.read(far_piece..far_piece + 1)?;
        Some((
            far_tile,
            far_list
                .get((far_tok_ord as usize) - far_start_ord)?
                .clone(),
        ))
    }

    /// Returns the 0-based table cell column ordinal at `byte` inside `tile` in `O(log B + piece)`.
    pub(crate) fn cell_column_at(&self, tile: usize, byte: usize) -> Option<u32> {
        let tile_pieces = self.pieces(tile)?;
        let (p_idx, p_start, rec) = self.tree.piece_at_byte(byte)?;
        if !tile_pieces.contains(&p_idx) {
            return None;
        }
        let base_cols = self.tree.cells_before(p_idx);
        let rel_byte = byte.saturating_sub(p_start);
        let mut local_col = 0usize;
        let mut inside_cell = rec.entry_state().mid_cell_slice();
        let mut has_inh_cell = inside_cell;
        let mut found_col: Option<usize> = None;
        let mut cell_starts: Vec<usize> = Vec::new();
        if has_inh_cell {
            cell_starts.push(p_start);
        }

        for trec in &rec.tape {
            if trec.tag == RecTag::ENTER {
                let is_cell = self
                    .table
                    .spec_of(RuleId(trec.rule_or_depth))
                    .and_then(|s| s.block)
                    .is_some_and(|b| {
                        (b.peer_kind)(ElemState {
                            rule: RuleId(trec.rule_or_depth),
                            ..ElemState::default()
                        }) == BlockPeerKind::TableCell
                    });
                if is_cell {
                    let s = trec.rel_start as usize;
                    let e = trec.rel_end as usize;
                    cell_starts.push(p_start + s);
                    if found_col.is_none()
                        && ((s < e && s <= rel_byte && rel_byte < e) || (s == e && rel_byte == s))
                    {
                        found_col = Some(base_cols + local_col);
                    }
                    local_col += 1;
                    inside_cell = false;
                    has_inh_cell = false;
                }
            } else if trec.tag == RecTag::EXIT && inside_cell {
                let e = trec.rel_end as usize;
                if found_col.is_none() && rel_byte < e {
                    found_col = Some(base_cols);
                }
                local_col += 1;
                inside_cell = false;
                has_inh_cell = false;
            }
        }
        if inside_cell {
            if found_col.is_none() {
                found_col = Some(base_cols);
            }
            if has_inh_cell {
                local_col += 1;
            }
        }
        if rec.exit_state().ends_line() {
            let table_cols_opt = rec
                .entry_state()
                .row_slice_info(self.table)
                .map(|(_, table_cols)| table_cols as usize)
                .or_else(|| {
                    rec.tape.iter().find_map(|trec| {
                        if trec.tag != RecTag::ENTER {
                            return None;
                        }
                        let t_st = rec.aux.states.get(trec.link as usize).copied()?;
                        let pk = self
                            .table
                            .spec_of(t_st.rule)
                            .and_then(|s| s.block)
                            .map(|b| (b.peer_kind)(t_st))?;
                        match pk {
                            BlockPeerKind::Table { cols } => Some(cols as usize),
                            BlockPeerKind::TableRow { .. } if t_st.word_a > 0 => {
                                Some(t_st.word_a as usize)
                            }
                            _ => None,
                        }
                    })
                });
            if let Some(max_cols) = table_cols_opt {
                if base_cols + local_col < max_cols {
                    let row_end = strip_line_end(
                        self.text,
                        Bounds::new(p_start, p_start + rec.piece_bytes()),
                    );
                    let pad_start = row_end.saturating_sub(1).max(p_start);
                    let has_cell_at_pad = cell_starts.contains(&pad_start);
                    if pad_start <= byte && byte < row_end && !has_cell_at_pad {
                        found_col = Some(base_cols + local_col);
                    }
                }
            }
        }
        found_col.map(narrow_wide)
    }

    /// Returns the full column alignment vector for a table tile in `O(log B + cols)`.
    pub(crate) fn table_columns(&self, tile: usize) -> Option<Vec<Flow>> {
        let pieces = self.pieces(tile)?;
        self.table_columns_for_pieces(pieces, true)
            .map(|(_, cols)| cols)
    }

    /// Returns `(start_column, column_alignments)` for the sub-part of `tile` around `bounds` in `O(log B + part)`.
    pub(crate) fn part_table_columns(
        &self,
        tile: usize,
        bounds: Bounds,
    ) -> Option<(u32, Vec<Flow>)> {
        let all_pieces = self.pieces(tile)?;
        let pieces = self.pieces_in(tile, bounds)?;
        self.table_columns_for_pieces(pieces.clone(), pieces == all_pieces)
    }

    fn table_columns_for_pieces(
        &self,
        pieces: Range<usize>,
        full_tile: bool,
    ) -> Option<(u32, Vec<Flow>)> {
        let (_, first_rec) = self.tree.piece_at(pieces.start)?;
        let mut cur_d = first_rec.entry_state().container_depth();
        for trec in &first_rec.skeleton.block_tape {
            if !matches!(trec.tag, RecTag::ENTER | RecTag::EXIT) {
                continue;
            }
            let has_state_link =
                trec.tag == RecTag::ENTER || (trec.flag & crate::contract::EXIT_FOLDED) != 0;
            let rule = if has_state_link {
                first_rec
                    .skeleton
                    .block_aux
                    .states
                    .get(trec.link as usize)
                    .map_or(RuleId(trec.rule_or_depth), |s| s.rule)
            } else {
                RuleId(trec.rule_or_depth)
            };
            let Some(sp) = self.table.spec_of(rule) else {
                continue;
            };
            let is_table_ev = sp.block.is_some_and(|b| {
                b.table_columns.is_some()
                    || matches!(
                        (b.peer_kind)(ElemState {
                            rule,
                            ..ElemState::default()
                        }),
                        BlockPeerKind::Table { .. }
                            | BlockPeerKind::TableRow { .. }
                            | BlockPeerKind::TableCell
                    )
            });
            if is_table_ev {
                break;
            }
            if sp.phase == Phase::Container {
                if trec.tag == RecTag::ENTER {
                    cur_d += 1;
                } else {
                    cur_d = cur_d.saturating_sub(1);
                }
            }
        }
        let table_depth = cur_d;
        let group = self.tree.peer_group_around(
            self.table,
            pieces.start,
            table_depth,
            self.doc_span_end,
        )?;
        let (o_start, o_rec) = self.tree.piece_at(group.start_piece)?;
        let mut table_state: Option<ElemState> = None;
        for trec in &o_rec.tape {
            if trec.tag == RecTag::ENTER {
                let st = o_rec
                    .aux
                    .states
                    .get(trec.link as usize)
                    .copied()
                    .unwrap_or(ElemState {
                        rule: RuleId(trec.rule_or_depth),
                        ..ElemState::default()
                    });
                if self
                    .table
                    .spec_of(st.rule)
                    .and_then(|s| s.block)
                    .is_some_and(|b| b.table_columns.is_some())
                {
                    table_state = Some(st);
                    break;
                }
            }
        }
        let st = table_state?;
        let col_fn = self.table.spec_of(st.rule)?.block?.table_columns?;
        let mut delim_holes = crate::text::HoleList::new();
        let line1_end = self
            .text
            .next_line_end(group.bounds.start)
            .min(self.text.len_bytes());
        let line2_end = self.text.next_line_end(line1_end).min(group.bounds.end);
        self.tree
            .collect_span_holes(Bounds::new(line1_end, line2_end), &mut delim_holes);
        let view = shell_lower_view(
            self.text,
            self.table,
            &o_rec.aux,
            (
                Bounds::new(o_start, o_start + o_rec.piece_bytes()),
                group.bounds,
            ),
            &[],
            delim_holes.as_slice(),
        );
        if full_tile {
            return Some((0, col_fn(&view, st, 0..usize::MAX)));
        }
        let start_col = self.tree.cells_before(pieces.start);
        let row_sub: crate::session::scope::RowCells = self.tree.sum_as(pieces);
        let take_cols = row_sub.cells.max(1);
        let cols = col_fn(&view, st, start_col..start_col.saturating_add(take_cols));
        let total_hint = st.word_a as usize;
        let lo = if cols.is_empty() && total_hint > 0 {
            start_col.min(total_hint)
        } else {
            start_col
        };
        Some((narrow_wide(lo), cols))
    }
}

fn split_node_into_shell(node: &mut Node) -> (u32, Vec<Node>, Vec<Node>, Option<usize>) {
    match &mut node.kind {
        Kind::Paragraph { content }
        | Kind::Heading { content, .. }
        | Kind::ListItem { content, .. }
        | Kind::TableCell { content }
        | Kind::DirectiveLabel { content } => (0, Vec::new(), core::mem::take(content), None),
        Kind::Callout {
            variant,
            title,
            content,
            ..
        } => {
            let slot = u32::from(variant.is_some());
            let head = title.take().unwrap_or_default();
            (slot, head, core::mem::take(content), None)
        }
        Kind::DirectiveBlock { label, content, .. } => {
            let head = label.take().into_iter().map(|b| *b).collect();
            (1, head, core::mem::take(content), None)
        }
        Kind::List { items, .. } => (0, Vec::new(), core::mem::take(items), None),
        Kind::DefinitionList { definitions } => (0, Vec::new(), core::mem::take(definitions), None),
        Kind::Table {
            columns,
            head,
            content,
        } => {
            let cols = columns.len();
            columns.clear();
            (
                1,
                core::mem::take(head),
                core::mem::take(content),
                Some(cols),
            )
        }
        _ => (0, Vec::new(), Vec::new(), None),
    }
}

struct RawTok {
    bounds: Bounds,
    tag: RecTag,
    lone_delim: bool,
    rule_or_depth: u16,
    is_block_rule: bool,
    is_fence_rule: bool,
    unit: u32,
}

#[derive(Clone, Copy)]
struct FrameSlot {
    unit: u32,
    rule: RuleId,
    opened_before: bool,
    closes_after: bool,
    is_fenced_head: Option<u16>,
}

fn count_inline_paired_before(tokens: &[Token], limit_idx: usize, host_bounds: Bounds) -> usize {
    tokens[..limit_idx]
        .iter()
        .filter(|t| {
            t.bounds.start >= host_bounds.start
                && t.bounds.end <= host_bounds.end
                && matches!(
                    t.class,
                    Class::Delimiter(Mark {
                        state: MarkState::Paired,
                        ..
                    })
                )
        })
        .count()
}

fn find_nth_inline_paired(tokens: &[Token], ord: usize, host_bounds: Bounds) -> Option<usize> {
    let mut seen = 0usize;
    for (idx, t) in tokens.iter().enumerate() {
        if t.bounds.start >= host_bounds.start
            && t.bounds.end <= host_bounds.end
            && matches!(
                t.class,
                Class::Delimiter(Mark {
                    state: MarkState::Paired,
                    ..
                })
            )
        {
            if seen == ord {
                return Some(idx);
            }
            seen += 1;
        }
    }
    None
}

// === Unresolved link / image reference projection (`O(k log B)`) ===

#[derive(Clone, Copy)]
struct AbsBare {
    span: Bounds,
    mark: BareMark,
}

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

type Run = (Range<usize>, Vec<UnresolvedReference>);

fn bare_pairs(brackets: &[AbsBare], end: usize) -> (Vec<BarePair>, Vec<Bounds>, Vec<usize>) {
    let (mut out, mut notes, mut open, mut links) = (vec![], vec![], vec![], vec![]);
    for bracket in brackets {
        match bracket.mark {
            BareMark::Open { .. } | BareMark::NoteOpen => open.push(*bracket),
            BareMark::Link => links.push(bracket.span.start),
            BareMark::Close => {
                if let Some(&AbsBare {
                    span,
                    mark:
                        BareMark::Open {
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
            BareMark::NoteClose => {
                if let Some(&AbsBare {
                    span,
                    mark: BareMark::NoteOpen,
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
            .filter(|b| b.mark == BareMark::NoteOpen)
            .map(|b| Bounds::new(b.span.start, end)),
    );
    (out, notes, links)
}

struct Walls {
    starts: Vec<usize>,
    inner: Vec<Option<Bounds>>,
    size: usize,
    least: Vec<usize>,
}

fn walls_of(pairs: &[BarePair], mut notes: Vec<Bounds>, links: &[usize]) -> Walls {
    let mut starts: Vec<usize> = pairs.iter().map(|p| p.open.start).collect();
    starts.extend(links);
    starts.sort_unstable();
    notes.sort_by_key(|note| (note.start, core::cmp::Reverse(note.end)));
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
    let size = starts.len().max(1).next_power_of_two();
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

impl Walls {
    fn set(&mut self, at: usize, formed: bool) {
        let index = self.starts.partition_point(|start| *start < at);
        if index >= self.starts.len() {
            return;
        }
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
        least < pair.open.end
    }
}

struct Sense {
    key: String,
    label: Bounds,
    next: Option<usize>,
}

impl Reader<'_> {
    fn bare_in(&self, pieces: Range<usize>) -> Option<Vec<AbsBare>> {
        let mut out = Vec::new();
        for piece in self.tree.bare_pieces(self.table, pieces) {
            let (base, rec) = self.tree.piece_at(piece)?;
            let base_cells = self.tree.cells_before(piece);

            for (hi, host) in rec.hosts.iter().enumerate() {
                if !rec.host_is_live(self.table, base_cells, hi) || host.cache.bares.is_empty() {
                    continue;
                }
                let host_base = base + host.slot.rel_bounds.start;
                for BareSpan { rel, mark } in host.cache.bares.iter().copied() {
                    out.push(AbsBare {
                        span: Bounds::new(host_base + rel.start, host_base + rel.end),
                        mark,
                    });
                }
            }
        }
        Some(out)
    }

    pub(crate) fn unresolved_in(&self, tile: usize) -> Option<Vec<UnresolvedReference>> {
        let pieces = self.pieces(tile)?;
        let (from, _) = self.tree.piece_at(pieces.start)?;
        let (end, rec) = self.tree.piece_at(pieces.end - 1)?;
        self.unresolved_at(tile, Bounds::new(from, end + rec.piece_bytes()))
    }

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

    pub(crate) fn unresolved_at(
        &self,
        tile: usize,
        part: Bounds,
    ) -> Option<Vec<UnresolvedReference>> {
        let pieces = self.pieces_in(tile, part)?;
        let tile_pieces = self.pieces(tile)?;
        if !self.tree.all_bares().abut {
            return Some(Vec::new());
        }
        let pieces = self.balanced(pieces, true, |piece| Some(piece..piece + 1))?;
        let (from, _) = self.tree.piece_at(tile_pieces.start)?;
        let (last, rec) = self.tree.piece_at(tile_pieces.end - 1)?;
        let within = Bounds::new(from, last + rec.piece_bytes());
        let mut out = self.unresolved_of(pieces)?;
        out.retain(|found| {
            found.whole.start < within.end
                && within.start < found.whole.end
                && found.whole.start <= part.end
                && part.start <= found.whole.end
        });
        Some(out)
    }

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
                self.beside(&pieces)
                    .or_else(|| self.tree.bare_back(pieces.start, 1))
            } else {
                None
            };
            let Some(piece) = piece else {
                return Some(pieces);
            };
            let add = more(piece)?;
            let next = pieces.start.min(add.start)..pieces.end.max(add.end);
            if next == pieces {
                return Some(pieces);
            }
            pieces = next;
        }
    }

    fn beside(&self, pieces: &Range<usize>) -> Option<usize> {
        let (from, _) = self.tree.piece_at(pieces.start)?;
        let (last, rec) = self.tree.piece_at(pieces.end - 1)?;
        let to = last + rec.piece_bytes();
        let bare = |piece: usize| self.bare_in(piece..piece + 1).unwrap_or_default();
        let opens = |one: &AbsBare| matches!(one.mark, BareMark::Open { .. });
        let closes = |one: &AbsBare| one.mark == BareMark::Close;
        let before = pieces.start.checked_sub(1).filter(|&prev| {
            bare(pieces.start)
                .first()
                .is_some_and(|one| one.span.start == from && opens(one))
                && bare(prev)
                    .last()
                    .is_some_and(|one| one.span.end == from && closes(one))
        });
        before.or_else(|| {
            let after = pieces.end;
            (self.tree.piece_at(after).is_some()
                && bare(pieces.end - 1)
                    .last()
                    .is_some_and(|one| one.span.end == to && closes(one))
                && bare(after)
                    .first()
                    .is_some_and(|one| one.span.start == to && opens(one)))
            .then_some(after)
        })
    }

    fn unresolved_of(&self, pieces: Range<usize>) -> Option<Vec<UnresolvedReference>> {
        let sum = self.tree.sum_as::<Bares>(pieces.clone());
        if sum.unresolved < 4 || !sum.abut {
            return Some(Vec::new());
        }
        let (last, rec) = self.tree.piece_at(pieces.end - 1)?;
        let end = last + rec.piece_bytes();
        let brackets = self.bare_in(pieces)?;
        let (pairs, notes, links) = bare_pairs(&brackets, end);
        let senses = self.senses(&pairs);
        let mut walls = walls_of(&pairs, notes, &links);
        let mut labels: BTreeMap<&str, Vec<usize>> = BTreeMap::new();
        for (index, sense) in senses.iter().enumerate() {
            if let Some(sense) = sense {
                labels.entry(sense.key.as_str()).or_default().push(index);
            }
        }
        let mut out = Vec::new();
        let mut taken = vec![false; pairs.len()];
        for group in labels.values() {
            let mut formed = Vec::new();
            let mut marked = Vec::new();
            for &index in group {
                let (pair, Some(sense)) = (&pairs[index], senses[index].as_ref()) else {
                    continue;
                };
                if taken[index] || !pair.link || (!pair.embed && walls.block(pair)) {
                    continue;
                }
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

    fn read_label(
        &self,
        anchor: usize,
        from: usize,
        until: Option<usize>,
        skip_indent: bool,
    ) -> Option<String> {
        let hooks = self.table.unresolved_ref_hooks()?;
        if until == Some(from) {
            return Some(String::new());
        }
        let (piece, mut base, _) = self.tree.piece_at_byte(anchor)?;
        let mut rec_iter = self.tree.records(piece);
        let mut rec = rec_iter.next()?.as_ref();
        let rel = anchor.saturating_sub(base);
        let mut host_idx = rec
            .hosts
            .iter()
            .position(|h| h.slot.rel_bounds.start <= rel && rel <= h.slot.rel_bounds.end)?;
        let mut out = Vec::new();
        let (mut escaped, mut lead, mut blank, mut before) = (false, false, false, 0u8);
        let mut counted = 0usize;

        loop {
            let host = &rec.hosts[host_idx];
            let abs_start = (base + host.slot.rel_bounds.start).max(from);
            let abs_end = until.map_or(base + host.slot.rel_bounds.end, |u| {
                (base + host.slot.rel_bounds.end).min(u)
            });
            if abs_start < abs_end {
                let mut pos = abs_start;
                let mut hole_idx = 0usize;
                let holes = &host.slot.rel_holes;
                while pos < abs_end {
                    while hole_idx < holes.len() && base + holes[hole_idx].end <= pos {
                        hole_idx += 1;
                    }
                    let part_e = if hole_idx < holes.len() {
                        let h_s = base + holes[hole_idx].start;
                        if h_s <= pos {
                            pos = (base + holes[hole_idx].end).min(abs_end);
                            hole_idx += 1;
                            continue;
                        }
                        h_s.min(abs_end)
                    } else {
                        abs_end
                    };
                    let mut chunks = self.text.raw_chunks(pos, part_e);
                    while let Some(slice) = chunks.next_bytes() {
                        for &byte in slice {
                            match byte {
                                b'\n' if before == b'\r' => {
                                    out.push(byte);
                                    before = byte;
                                    escaped = false;
                                    continue;
                                }
                                b'\n' | b'\r' if blank => return None,
                                b'\n' | b'\r' => (blank, lead) = (true, true),
                                b' ' | b'\t' if lead => {
                                    if !matches!(before, b' ' | b'\t') {
                                        out.push(byte);
                                        before = byte;
                                    }
                                    escaped = false;
                                    continue;
                                }
                                b if b == hooks.open_code && !escaped => {
                                    return None;
                                }
                                b if b == hooks.close_code && !escaped => {
                                    return if until.is_none() {
                                        String::from_utf8(out).ok()
                                    } else {
                                        None
                                    };
                                }
                                _ => (blank, lead) = (false, false),
                            }
                            if !(skip_indent && matches!(byte, b'\n' | b'\r'))
                                && (byte & 0xC0) != 0x80
                            {
                                counted += 1;
                                if counted > hooks.max_chars {
                                    return None;
                                }
                            }
                            out.push(byte);
                            escaped = !escaped && byte == hooks.escape_code;
                            before = byte;
                        }
                    }
                    pos = part_e;
                }
            }
            if until.is_some_and(|u| base + host.slot.rel_bounds.end >= u) {
                return String::from_utf8(out).ok();
            }
            if !host.slot.linked_next {
                break;
            }
            base += rec.piece_bytes();
            rec = rec_iter.next()?.as_ref();
            host_idx = rec.hosts.iter().position(|h| h.slot.linked_prev)?;
        }
        until.and_then(|_| String::from_utf8(out).ok())
    }

    fn written(&self, label: Bounds, skip_indent: bool) -> Option<String> {
        self.read_label(label.start, label.start, Some(label.end), skip_indent)
    }

    fn has_label_at(&self, open: usize) -> bool {
        let Some(hooks) = self.table.unresolved_ref_hooks() else {
            return false;
        };
        self.text.byte_at(open) == Some(hooks.open_code)
            && self
                .read_label(open, open + 1, None, true)
                .and_then(|text| (hooks.format_ref_label)(&text, true, false))
                .is_some()
    }

    fn senses(&self, pairs: &[BarePair]) -> Vec<Option<Sense>> {
        let Some(hooks) = self.table.unresolved_ref_hooks() else {
            return (0..pairs.len()).map(|_| None).collect();
        };
        let mut starts: Vec<usize> = (0..pairs.len()).collect();
        starts.sort_by_key(|&index| pairs[index].open.start);
        let inner = |pair: &BarePair| Bounds::new(pair.open.end, pair.close.start);
        let mut labels: Vec<Option<Option<String>>> = vec![None; pairs.len()];
        let mut label_key = |at: usize| {
            labels[at]
                .get_or_insert_with(|| {
                    self.written(inner(&pairs[at]), true)
                        .and_then(|text| (hooks.format_ref_label)(&text, true, false))
                })
                .clone()
        };
        let mut owns: Vec<Option<Option<String>>> = vec![None; pairs.len()];
        let mut own_key = |at: usize| {
            owns[at]
                .get_or_insert_with(|| {
                    let pair = &pairs[at];
                    let span = Bounds::new(
                        (pair.open.end + usize::from(pair.caret)).min(pair.close.start),
                        pair.close.start,
                    );
                    self.written(span, false)
                        .and_then(|text| (hooks.format_ref_label)(&text, false, pair.caret))
                })
                .clone()
        };
        let mut out = Vec::with_capacity(pairs.len());
        for (index, pair) in pairs.iter().enumerate() {
            let place = starts.partition_point(|&other| pairs[other].open.start < pair.close.end);
            let next = starts
                .get(place)
                .copied()
                .filter(|&next| pairs[next].open.start == pair.close.end && pairs[next].plain);
            let full = next
                .filter(|&next| pairs[next].open.end < pairs[next].close.start)
                .and_then(|next| Some((next, label_key(next)?)));
            if next.is_none() && self.has_label_at(pair.close.end) {
                out.push(None);
                continue;
            }
            let sense = match full {
                Some((at, key)) => Some(Sense {
                    key,
                    label: inner(&pairs[at]),
                    next,
                }),
                None => own_key(index).map(|key| Sense {
                    key,
                    label: inner(pair),
                    next: next.filter(|&next| pairs[next].open.end == pairs[next].close.start),
                }),
            };
            out.push(sense);
        }
        out
    }
}
