//! Canonical windowed part, shell, and token lowering over [`TileTree`] (`L4`-base).
//!
//! Both [`crate::session::driver`] (`L4` incremental `Cause::Structure`, `touched_parts`, and
//! `ContainerDelta` evaluation) and [`crate::session::read`] (`L5` stateless [`Snapshot`]
//! projections) route through [`PartView`]. There is no second tape-to-AST/shell/token
//! lowering pipeline anywhere in `session/`.

use crate::ast::{Attributes, Bounds, Flow, Kind, Node};
use crate::contract::{
    ElemState, OwnerId, Phase, RecTag, RuleId, TapeAux, TapeRec, EXIT_FOLDED, NONE_LINK,
};
pub use crate::contract::{MarkRole, MarkState};
use crate::kernel::probe::{
    attach_attrs_to_node, BlockPeerKind, BlockSidecar, BuiltChild, ElemRole, InlineNodeAction,
    WalkLeaf, WindowTapeAccess, EXIT_BEFORE_PIECE, LONE_DELIM_LEAF, SPLIT_CONT_LEAF,
};
use crate::kernel::table::PhaseTable;
use crate::kernel::walk::{
    assemble_block_sequence, assemble_inline_slice_with_buf, clamp_last_spine, shell_lower_view,
    shell_lower_view_clipped, SeedFrame, TapeWalker,
};
use crate::session::scope::{
    same_shell_form, Balance, ContainerOpener, LeftBorder, NodeHead, RowCells, VeilTag,
};
use crate::session::tree::{
    inherited_container_exit, token_leaf_fusion, PieceRecord, ScopeWindowInfo, TileTree,
};
use crate::text::{CloserMask, HoleList, TextStore};
use crate::util::parts::strip_line_end;
use core::ops::Range;
use std::collections::BTreeMap;
use std::sync::Arc;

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

/// Internal per-container descriptor built during [`PartView::plan_part`].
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

/// Text materialization mode for [`PartView::plan_part_mode`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum TextMode {
    /// Materialize full AST literals and [`LeafPiece`] text.
    Full,
    /// Omit text payload strings (used when lowering skeleton heads for token ownership).
    OmitText,
    /// Materialize text clipped to `win_bounds` (`O(|win|)` structural window comparison).
    Clipped,
}

/// Intra-tile piece window (`L4`-base).
#[derive(Clone, Debug)]
pub(crate) struct PartSlice {
    pub pieces: Range<usize>,
}

/// Enclosing container or multi-tile peer shell resolved for a tile (`L4`-base).
#[derive(Clone, Debug)]
pub(crate) struct ShellItem {
    pub opener_owner: OwnerId,
    pub bounds: Bounds,
    pub spans_multiple_tiles: bool,
    pub head: NodeHead,
    pub table_state: Option<ElemState>,
}

/// Pluggable scope-query cache so `driver` can memoize `O(log B)` tree queries across an
/// [`EditDiff`][crate::session::EditDiff] pass while `read` remains `100%` stateless.
pub(crate) trait ScopeCache {
    fn cont_scope(
        &mut self,
        tree: &TileTree,
        table: &PhaseTable,
        piece_idx: usize,
        depth: usize,
        span_end: usize,
    ) -> Option<ScopeWindowInfo>;

    fn peer_scope(
        &mut self,
        tree: &TileTree,
        table: &PhaseTable,
        piece_idx: usize,
        depth: usize,
        span_end: usize,
    ) -> Option<ScopeWindowInfo>;

    fn tail_peer_scope(
        &mut self,
        tree: &TileTree,
        table: &PhaseTable,
        piece_idx: usize,
        depth: usize,
        span_end: usize,
    ) -> Option<ScopeWindowInfo>;

    fn def_scope(
        &mut self,
        tree: &TileTree,
        table: &PhaseTable,
        piece_idx: usize,
        depth: usize,
        span_end: usize,
    ) -> Option<ScopeWindowInfo>;
}

/// Stateless lowering handle over `(TileTree, TextStore, PhaseTable)` (`L4`-base).
#[derive(Clone, Copy)]
pub(crate) struct PartView<'a> {
    pub tree: &'a TileTree,
    pub text: &'a TextStore,
    pub table: &'a PhaseTable,
    pub doc_span_end: usize,
}

pub(crate) fn narrow(index: usize) -> u16 {
    u16::try_from(index).unwrap_or(u16::MAX)
}

pub(crate) fn narrow_wide(index: usize) -> u32 {
    u32::try_from(index).unwrap_or(u32::MAX)
}

fn holds(outer: Bounds, inner: Bounds) -> bool {
    outer.start <= inner.start && inner.end <= outer.end
}

pub(crate) fn mark(role: MarkRole, state: MarkState, partner: Option<Partner>) -> Class {
    Class::Delimiter(Mark {
        role,
        state,
        partner,
    })
}

fn local_bounds(bounds: Bounds, base: usize) -> Bounds {
    Bounds::new(
        bounds.start.saturating_sub(base),
        bounds.end.saturating_sub(base),
    )
}

impl WindowTapeAccess for PartView<'_> {
    fn piece_index_at(&self, byte_offset: usize) -> Option<usize> {
        self.tree.piece_at_byte(byte_offset).map(|(idx, _, _)| idx)
    }

    fn piece_tape_at<'s>(
        &'s self,
        piece_idx: usize,
        scratch: &'s mut [TapeRec; 1],
        vacant_aux: &'s TapeAux,
    ) -> Option<(Bounds, &'s [TapeRec], &'s TapeAux)> {
        let (start, rec, v_tag) = self.tree.piece_at_with_tag(piece_idx)?;
        let tape_slice = rec.effective_tape(v_tag, scratch);
        let aux_ref = if v_tag.as_spec().is_some() {
            vacant_aux
        } else {
            &rec.aux
        };
        Some((
            Bounds::new(start, start + rec.piece_bytes()),
            tape_slice,
            aux_ref,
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

    fn last_attr_anchor_span(&self, after_open: usize, close_end: usize) -> Option<Bounds> {
        self.tree
            .last_attr_anchor_span(self.text, after_open, close_end)
    }
}

impl<'a> PartView<'a> {
    #[must_use]
    pub(crate) const fn new(
        tree: &'a TileTree,
        text: &'a TextStore,
        table: &'a PhaseTable,
        doc_span_end: usize,
    ) -> Self {
        Self {
            tree,
            text,
            table,
            doc_span_end,
        }
    }

    /// Materializes the canonical `Kind::Document` AST in `O(n)` via [`TapeWalker::lower_document`].
    #[must_use]
    pub(crate) fn materialize_ast(&self) -> Node {
        let vacant_aux = TapeAux::default();
        let all_pieces: Vec<(&Arc<PieceRecord>, VeilTag)> = self.tree.records_with_tag(0).collect();
        let mut veiled_scratch: Vec<[TapeRec; 1]> = vec![
            [TapeRec {
                tag: RecTag::SPACE,
                flag: 0,
                rule_or_depth: 0,
                rel_start: 0,
                rel_end: 0,
                link: NONE_LINK,
            }];
            all_pieces.len()
        ];
        let mut refs: Vec<(Bounds, &[TapeRec], &TapeAux)> = Vec::with_capacity(all_pieces.len());
        let mut start = 0usize;
        for ((rec, v_tag), sc) in all_pieces.into_iter().zip(veiled_scratch.iter_mut()) {
            let end = start + rec.piece_bytes();
            let tape_slice = rec.effective_tape(v_tag, sc);
            let aux_ref = if v_tag.as_spec().is_some() {
                &vacant_aux
            } else {
                &rec.aux
            };
            refs.push((Bounds::new(start, end), tape_slice, aux_ref));
            start = end;
        }
        let mut root = TapeWalker::lower_document(self.text, self.table, &refs);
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
        self.pieces_in_span(&tile_pieces, bounds)
    }

    #[must_use]
    pub(crate) fn pieces_in_span(
        &self,
        tile_pieces: &Range<usize>,
        bounds: Bounds,
    ) -> Option<Range<usize>> {
        let (t_start, _) = self.tree.piece_at(tile_pieces.start)?;
        let (last_s, last_rec) = self.tree.piece_at(tile_pieces.end - 1)?;
        let t_end = last_s + last_rec.piece_bytes();
        if bounds.start > bounds.end || bounds.start < t_start || bounds.end > t_end {
            return None;
        }
        if bounds == Bounds::new(t_start, t_end) || tile_pieces.len() == 1 {
            return Some(tile_pieces.clone());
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

        Some(self.tree.snap_split_delim_pieces(tile_pieces, p_lo, p_hi))
    }

    /// Returns the [`PartSlice`] inside `tile` covering `bounds` in `O(log B)`.
    #[must_use]
    pub(crate) fn part_in(&self, tile: usize, bounds: Bounds) -> Option<PartSlice> {
        let tile_pieces = self.tree.tile_pieces(tile)?;
        self.part_in_span(&tile_pieces, bounds)
    }

    #[must_use]
    pub(crate) fn part_in_span(
        &self,
        tile_pieces: &Range<usize>,
        bounds: Bounds,
    ) -> Option<PartSlice> {
        let pieces = self.pieces_in_span(tile_pieces, bounds)?;
        Some(PartSlice { pieces })
    }

    /// Returns the exact [`Bounds`] of the part inside `tile` covering `bounds` in `O(log B)`.
    #[must_use]
    pub(crate) fn part_bounds_in(&self, tile: usize, bounds: Bounds) -> Option<Bounds> {
        let part = self.part_in(tile, bounds)?;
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
        let first_plan = self.plan_part_with_limit(
            PartSlice {
                pieces: pieces.start..pieces.start + 1,
            },
            TextMode::OmitText,
            None,
            false,
            Some(&pieces),
        )?;
        let clipped_mid_tile = first_plan.bounds.end < tile_bounds.end;
        let tail_open_rule = if clipped_mid_tile {
            last_rec.exit_state().tape_leaf().and_then(|(st, _)| {
                let closed_before_next = last_rec.exit_state().ends_line()
                    && self
                        .tree
                        .piece_with_tag(pieces.end)
                        .is_some_and(|(next_rec, n_tag)| {
                            n_tag.as_spec().is_none()
                                && next_rec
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
        for trec in &rec.skeleton.block_tape {
            if trec.tag == RecTag::ENTER {
                let st = rec
                    .skeleton
                    .block_aux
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
                    return Some((
                        st,
                        &rec.skeleton.block_aux,
                        p_start + trec.rel_start as usize,
                    ));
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

    /// Extracts `(folded_state, folded_aux, anchor, attrs)` from the final piece of `scope_info` at `scope_depth`.
    fn resolve_folded_sidecars(
        &self,
        scope_info: &ScopeWindowInfo,
        scope_depth: usize,
        base_state: ElemState,
        win_pieces: Option<&Range<usize>>,
    ) -> (ElemState, Option<&'a TapeAux>, Option<String>, Attributes) {
        resolve_folded_sidecars_in_tree(
            self.tree,
            self.text,
            self.table,
            scope_info,
            scope_depth,
            base_state,
            win_pieces,
        )
    }

    /// Lowers the sub-part window `part` (`1..=k` pieces inside one tile) into a [`Plan`] in `O(log B + part)`.
    pub(crate) fn plan_part(&self, part: PartSlice, omit_text_data: bool) -> Option<Plan> {
        let mode = if omit_text_data {
            TextMode::OmitText
        } else {
            TextMode::Full
        };
        self.plan_part_mode(part, mode)
    }

    pub(crate) fn plan_part_mode(&self, part: PartSlice, mode: TextMode) -> Option<Plan> {
        self.plan_part_with_limit(part, mode, None, false, None)
    }

    /// Returns `true` when the piece seam `lhs_idx | rhs_idx` inside tile `tp_start..` is a
    /// mid-line prose/delimiter seam with zero crossing non-delimiter inline frames, ink already
    /// established before the seam on `lhs_idx`'s active line, and ink starting immediately on
    /// `rhs_idx` before any line break or backward-attaching sidecar.
    pub(crate) fn inline_seam_independent(
        &self,
        tp_start: usize,
        lhs_idx: usize,
        rhs_idx: usize,
    ) -> bool {
        let (Some((lhs_pos, lhs_rec, lhs_tag)), Some((rhs_pos, rhs_rec, rhs_tag))) = (
            self.tree.piece_at_with_tag(lhs_idx),
            self.tree.piece_at_with_tag(rhs_idx),
        ) else {
            return false;
        };
        if lhs_rec.exit_state().ends_line()
            || rhs_rec.entry_state().inline_slice_state().is_none()
            || self.tree.non_delim_open_before(tp_start, rhs_idx) > 0
        {
            return false;
        }
        let is_delim_rule = |raw_r: u16| {
            raw_r != 0
                && self
                    .table
                    .spec_of(RuleId(raw_r))
                    .is_some_and(|sp| sp.phase == Phase::Delimiter)
        };
        let has_non_ws = |from_b: usize, to_b: usize| {
            (from_b..to_b)
                .any(|at| !matches!(self.text.byte_at(at), Some(b' ' | b'\t' | b'\r' | b'\n')))
        };

        let lhs_len = lhs_rec.piece_bytes();
        if lhs_len == 0 {
            return false;
        }
        let mut lhs_scratch = [TapeRec {
            tag: RecTag::SPACE,
            flag: 0,
            rule_or_depth: 0,
            rel_start: 0,
            rel_end: 0,
            link: NONE_LINK,
        }];
        let mut rhs_scratch = lhs_scratch;
        let lhs_tape = lhs_rec.effective_tape(lhs_tag, &mut lhs_scratch);
        let rhs_tape = rhs_rec.effective_tape(rhs_tag, &mut rhs_scratch);

        let mut tail_idx = lhs_tape.len();
        while tail_idx > 0 {
            let trec = lhs_tape[tail_idx - 1];
            if trec.tag == RecTag::EXIT {
                if (trec.flag & (EXIT_FOLDED | EXIT_BEFORE_PIECE)) != 0
                    || (trec.rel_end as usize) != lhs_len
                    || !is_delim_rule(trec.rule_or_depth)
                {
                    return false;
                }
                tail_idx -= 1;
            } else {
                break;
            }
        }
        if tail_idx == 0 {
            return false;
        }
        let last_leaf = lhs_tape[tail_idx - 1];
        let tail_ok = (last_leaf.rel_end as usize) == lhs_len
            && (last_leaf.flag & LONE_DELIM_LEAF) == 0
            && ((last_leaf.tag == RecTag::CONTENT && last_leaf.link == NONE_LINK)
                || (is_delim_rule(last_leaf.rule_or_depth)
                    && last_leaf
                        .tag
                        .as_delimiter()
                        .is_some_and(|(_, ms)| ms == MarkState::Paired)));
        if !tail_ok {
            return false;
        }

        let mut saw_line_ink = false;
        for trec in lhs_tape[..tail_idx].iter().rev() {
            if trec.tag == RecTag::SPACE && trec.flag == 1 {
                break;
            }
            if is_delim_rule(trec.rule_or_depth)
                && trec
                    .tag
                    .as_delimiter()
                    .is_some_and(|(_, ms)| ms == MarkState::Paired)
            {
                saw_line_ink = true;
                break;
            }
            if trec.tag == RecTag::CONTENT
                && has_non_ws(
                    lhs_pos + trec.rel_start as usize,
                    lhs_pos + (trec.rel_end as usize).min(lhs_len),
                )
            {
                saw_line_ink = true;
                break;
            }
        }
        if !saw_line_ink {
            return false;
        }

        let starts_with_paired_delim = |tape: &[TapeRec], at_idx: usize, rel_at: u32| -> bool {
            let Some(r0) = tape.get(at_idx).copied() else {
                return false;
            };
            if r0.rel_start != rel_at {
                return false;
            }
            if is_delim_rule(r0.rule_or_depth)
                && (r0.flag & SPLIT_CONT_LEAF) == 0
                && r0
                    .tag
                    .as_delimiter()
                    .is_some_and(|(_, ms)| ms == MarkState::Paired)
            {
                return true;
            }
            r0.tag == RecTag::ENTER
                && (r0.flag & EXIT_FOLDED) == 0
                && is_delim_rule(r0.rule_or_depth)
                && tape.get(at_idx + 1).is_some_and(|r1| {
                    r1.rel_start == rel_at
                        && (r1.flag & SPLIT_CONT_LEAF) == 0
                        && r1
                            .tag
                            .as_delimiter()
                            .is_some_and(|(_, ms)| ms == MarkState::Paired)
                })
        };

        if starts_with_paired_delim(rhs_tape, 0, 0) {
            return true;
        }
        let Some(t0) = rhs_tape.first().copied() else {
            return false;
        };
        let rhs_len = rhs_rec.piece_bytes();
        t0.rel_start == 0
            && t0.tag == RecTag::CONTENT
            && t0.rel_end > 0
            && t0.link == NONE_LINK
            && (t0.flag & (SPLIT_CONT_LEAF | LONE_DELIM_LEAF)) == 0
            && (has_non_ws(rhs_pos, rhs_pos + (t0.rel_end as usize).min(rhs_len))
                || starts_with_paired_delim(rhs_tape, 1, t0.rel_end))
    }

    #[allow(clippy::too_many_lines)]
    pub(crate) fn plan_part_with_limit(
        &self,
        part: PartSlice,
        mode: TextMode,
        max_inline_seeds: Option<usize>,
        omit_delim_frames: bool,
        tile_span_hint: Option<&Range<usize>>,
    ) -> Option<Plan> {
        let omit_text_data = mode == TextMode::OmitText;
        let pieces = part.pieces;
        if pieces.is_empty() {
            return None;
        }
        let vacant_aux = TapeAux::default();
        let (raw_win_start, first_rec, first_tag) = self.tree.piece_at_with_tag(pieces.start)?;
        let (last_start, last_rec) = self.tree.piece_at(pieces.end - 1)?;
        let win_bounds = Bounds::new(raw_win_start, last_start + last_rec.piece_bytes());
        let clip_window = (mode == TextMode::Clipped).then_some(win_bounds);
        let win_start = win_bounds.start;

        // 1. Seed pre-existing enclosing container frames and active multi-piece leaf/row frames.
        let entry = first_rec.entry_state();
        let entry_depth = entry.container_depth();
        let mut seeds: Vec<SeedFrame<'a>> = Vec::with_capacity(entry_depth + 2);
        let mut seed_scopes: Vec<(usize, RuleId, Option<ScopeWindowInfo>)> =
            Vec::with_capacity(entry_depth + 2);

        let mut pre_leaf_exited = false;
        let mut pre_cont_keep = entry_depth;
        if first_tag.as_spec().is_none() {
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

        // Seed active multi-piece leaf (`RawLeaf`, `Prose`, `TableRows`) or mid-line inline/row frame.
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

        // Seed mid-row `TableRow` frame when `entry` resumes inside a sliced table row or cell.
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
                let row_end = self.find_row_end_byte(pieces.start);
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
        let tile_span_opt = if omit_delim_frames || !self.tree.has_cross_inline_frames() {
            None
        } else if let Some(tp_hint) = tile_span_hint {
            Some(tp_hint.clone())
        } else {
            self.tree
                .tile_of(pieces.start)
                .and_then(|t| self.tree.tile_pieces(t))
        };
        let mut seeded_inlines = 0usize;
        if let Some(ref tp) = tile_span_opt {
            if tp.start < pieces.start
                && (!omit_delim_frames
                    || self.tree.non_delim_open_before(tp.start, pieces.start) > 0)
            {
                let inline_seeds = self.tree.open_inline_seeds_at_limited(
                    self.table,
                    tp.start,
                    pieces.start,
                    raw_win_start,
                    omit_delim_frames,
                    max_inline_seeds,
                );
                seeded_inlines = inline_seeds.len();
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
            if pieces.end < tp.end
                && (!omit_delim_frames || self.tree.non_delim_open_before(tp.start, pieces.end) > 0)
            {
                let end_limit = max_inline_seeds.map(|_| {
                    let win_bal = self.tree.inline_balance_in(pieces.clone());
                    seeded_inlines.saturating_sub(win_bal.closes as usize)
                        + (win_bal.opens as usize)
                        + 2
                });
                self.tree.open_inline_ends_after_limited(
                    self.table,
                    pieces.end,
                    tp.end,
                    raw_end_b,
                    omit_delim_frames,
                    end_limit,
                )
            } else {
                Vec::new()
            }
        } else {
            Vec::new()
        };

        // 2. Collect window piece tapes (plus any leading `EXIT_BEFORE_PIECE` closers at `pieces.end`
        //    when the window ends at a line boundary) and run `TapeWalker::lower_window_clipped`.
        let head_rel_end = first_rec.piece_bytes();
        let mid_host_buf = [TapeRec {
            tag: RecTag::CONTENT,
            flag: 0,
            rule_or_depth: 0,
            rel_start: 0,
            rel_end: narrow_wide(head_rel_end),
            link: NONE_LINK,
        }];
        let mut one_scratch = [TapeRec {
            tag: RecTag::SPACE,
            flag: 0,
            rule_or_depth: 0,
            rel_start: 0,
            rel_end: 0,
            link: NONE_LINK,
        }];
        let mut multi_scratch: Vec<[TapeRec; 1]> = if pieces.len() > 1 {
            vec![one_scratch; pieces.len()]
        } else {
            Vec::new()
        };
        let mut piece_slices: Vec<(Bounds, &[TapeRec], &TapeAux)> =
            Vec::with_capacity(pieces.len() + 1);
        let mut pre_holes = HoleList::new();
        if pieces.len() == 1 {
            for &rh in &first_rec.skeleton.rel_holes {
                pre_holes.push_merged(Bounds::new(
                    win_bounds.start + rh.start,
                    win_bounds.start + rh.end,
                ));
            }
            let pure_mid_delim_host = omit_delim_frames
                && omit_text_data
                && head_rel_end > 0
                && first_rec.cached_stats.all_mid_chain
                && !first_rec.cached_stats.has_line_end
                && !entry.ends_line()
                && first_rec.cached_stats.non_delim_frames == Balance::default()
                && first_rec.skeleton.rel_holes.is_empty()
                && first_rec.skeleton.block_tape.len() == 1
                && first_rec.skeleton.block_tape[0].tag == RecTag::HOST;
            if pure_mid_delim_host {
                piece_slices.push((win_bounds, &mid_host_buf, &vacant_aux));
            } else {
                let tape_slice = first_rec.effective_tape(first_tag, &mut one_scratch);
                let aux_ref = if first_tag.as_spec().is_some() {
                    &vacant_aux
                } else {
                    &first_rec.aux
                };
                piece_slices.push((win_bounds, tape_slice, aux_ref));
            }
        } else {
            let mut cur_b = raw_win_start;
            let recs_with_tag: Vec<(&Arc<PieceRecord>, VeilTag)> = self
                .tree
                .records_with_tag(pieces.start)
                .take(pieces.len())
                .collect();
            for ((rec, v_tag), sc) in recs_with_tag.into_iter().zip(multi_scratch.iter_mut()) {
                for &rh in &rec.skeleton.rel_holes {
                    pre_holes.push_merged(Bounds::new(cur_b + rh.start, cur_b + rh.end));
                }
                let next_b = cur_b + rec.piece_bytes();
                let tape_slice = rec.effective_tape(v_tag, sc);
                let aux_ref = if v_tag.as_spec().is_some() {
                    &vacant_aux
                } else {
                    &rec.aux
                };
                piece_slices.push((Bounds::new(cur_b, next_b), tape_slice, aux_ref));
                cur_b = next_b;
            }
        }
        if last_rec.exit_state().ends_line() {
            if let Some((next_rec, next_tag)) = self.tree.piece_with_tag(pieces.end) {
                if next_tag.as_spec().is_none() {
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
        }
        let mut win_out = TapeWalker::lower_window_clipped(
            (self.text, self.table),
            Some(self),
            &seeds,
            &piece_slices,
            (win_bounds, omit_text_data, clip_window, omit_delim_frames),
            &unwound_ends,
            Some(pre_holes),
        );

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
                        .unwrap_or_else(|| self.find_row_end_byte(anchor_piece)),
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
                self.resolve_folded_sidecars(sc, cur_scope_depth, pf.state, Some(&pieces))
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
            let view = shell_lower_view_clipped(
                (self.text, self.table),
                eff_aux,
                (extent, full_bounds),
                &pf.leaves,
                hole_slice,
                (omit_text_data, clip_window),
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
                        header_anc = resolve_list_item_first_line_anchor(
                            self.tree,
                            self.text,
                            self.table,
                            sc,
                            cur_scope_depth,
                        );
                    }
                }
            }
            if header_anc.is_some() && self.table.is_prose_fallback(eff_state.rule) {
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
                        let (op_tape, op_aux) = if op_rec.cached_stats.has_host_sidecar {
                            (&*op_rec.tape, &op_rec.aux)
                        } else {
                            (&*op_rec.skeleton.block_tape, &op_rec.skeleton.block_aux)
                        };
                        let mut cur_d = op_rec.entry_state().container_depth();
                        let mut in_aim = false;
                        let mut local_sub = 0usize;
                        for (t_idx, trec) in op_tape.iter().enumerate() {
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
                                    match TapeWalker::eval_tape_sidecar_at(
                                        self.text,
                                        self.table,
                                        (op_start, op_tape, op_aux),
                                        t_idx,
                                        true,
                                        Vec::new,
                                    ) {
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
                                                        .resolve_folded_sidecars(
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

            // Extract container head children (`Callout` header/title, `DirectiveLabel`, `Table` head row).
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
                                        let (_, _, c_anc, c_attrs) = self.resolve_folded_sidecars(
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

            // Compute `LeafPiece` when `pf` is a verbatim `RawLines` block.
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
            let inline_nodes = assemble_inline_slice_with_buf(
                (self.text, Some(self.table)),
                hole_slice,
                &body_leaves,
                body_children,
                (body_host_delim, body_at_start, body_at_end, omit_text_data),
                &mut win_out.read_buf,
            );
            if final_nodes.is_empty() {
                final_nodes = inline_nodes;
            } else {
                final_nodes.extend(inline_nodes);
            }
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
            let row_head = heads
                .iter()
                .rev()
                .find(|h| matches!(h.shown.shell.kind, Kind::TableRow { .. }));
            let row_ends_here = row_head.map_or_else(
                || last_rec.exit_state().ends_line(),
                |h| win_bounds.start < h.bounds.end && win_bounds.end >= h.bounds.end,
            );
            if let Some(max_cols) = active_table_cols {
                if row_ends_here && col_ord < max_cols {
                    let row_floor =
                        row_head.map_or(win_bounds.start, |h| h.bounds.start.max(win_bounds.start));
                    let stripped_win_end = strip_line_end(self.text, win_bounds);
                    let pad_end =
                        row_head.map_or(stripped_win_end, |h| h.bounds.end.min(stripped_win_end));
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
        let leaf_exited_before = |r: &PieceRecord| -> bool {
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
        let next_is_anchor = self
            .tree
            .piece_item(line_last_piece + 1)
            .is_some_and(|r| matches!(r.skeleton.scope.first, LeftBorder::Anchor { .. }));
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
                        if p0 < prev_start {
                            group = ScopeWindowInfo {
                                start_piece: p0,
                                ..group
                            };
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
                        group = ScopeWindowInfo {
                            start_piece: next_p,
                            ..group
                        };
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
        for trec in &rec.skeleton.block_tape {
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
                    let has_close_delim = rec.skeleton.block_tape.iter().any(|r| {
                        r.tag == RecTag::delimiter(MarkRole::Close, MarkState::Paired)
                            && r.rule_or_depth == rule.0
                    });
                    let st = ((trec.flag & EXIT_FOLDED) != 0)
                        .then(|| {
                            rec.skeleton
                                .block_aux
                                .states
                                .get(trec.link as usize)
                                .copied()
                        })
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
        for trec in &rec.skeleton.block_tape {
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
        let part = PartSlice { pieces };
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

        let block_frame_floor = open_frames.len();
        let mut rem_inherited_inline = if self.tree.has_cross_inline_frames() {
            self.tree
                .tile_of(pieces.start)
                .and_then(|t| self.tree.tile_pieces(t))
                .map_or(0, |tp| self.tree.inline_open_before(tp.start, pieces.start))
        } else {
            0
        };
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
            let (fusable, eff_rule) = token_leaf_fusion(tag, flag, rule_or_depth);
            if fusable {
                if let Some(prev) = raw_toks.last_mut() {
                    let (_, prev_eff) = token_leaf_fusion(prev.tag, 0, prev.rule_or_depth);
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

        let mut scratch = [TapeRec {
            tag: RecTag::SPACE,
            flag: 0,
            rule_or_depth: 0,
            rel_start: 0,
            rel_end: 0,
            link: NONE_LINK,
        }];
        for (rec, v_tag) in self.tree.records_with_tag(pieces.start).take(pieces.len()) {
            let p_bytes = rec.piece_bytes();
            let mut pos = 0usize;

            for trec in rec.effective_tape(v_tag, &mut scratch) {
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
                                tail_rec.skeleton.block_tape.iter().any(|tr| {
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
    pub(crate) fn piece_fast_tokens(&self, piece_idx: usize) -> Option<Vec<Token>> {
        let span = piece_idx..piece_idx + 1;
        let part = PartSlice {
            pieces: span.clone(),
        };
        let (raw_toks, frames) = self.collect_raw_tokens(&part, None)?;
        let has_delim_tok = raw_toks.iter().any(|rt| rt.tag.as_delimiter().is_some());
        if has_delim_tok {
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
        }
        let mut tokens: Vec<Token> = Vec::with_capacity(raw_toks.len());
        let mut unit_lists: Vec<Vec<usize>> = if has_delim_tok {
            vec![Vec::new(); frames.len()]
        } else {
            Vec::new()
        };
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
        if has_delim_tok {
            self.pair_unit_delimiters(&span, &raw_toks, &frames, unit_lists, None, &mut tokens);
        }
        Some(tokens)
    }

    #[allow(clippy::too_many_lines)]
    pub(crate) fn tokens_of_part(&self, part: &PartSlice, plan: &Plan) -> Option<Vec<Token>> {
        enum FlatStep<'b> {
            Enter(&'b Node),
            Leave(usize),
        }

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
                    let mark_at = stack_visit.len();
                    node.kind.each(|ch| stack_visit.push(FlatStep::Enter(ch)));
                    stack_visit[mark_at..].reverse();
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

        let (raw_toks, frames) = self.collect_raw_tokens(part, Some(&plan.heads))?;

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

        self.pair_unit_delimiters(
            &part.pieces,
            &raw_toks,
            &frames,
            unit_lists,
            Some(&html_blocks),
            &mut tokens,
        );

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

    /// Returns the 0-based table cell column ordinal at `byte` inside `tile` in `O(log B + piece)`.
    pub(crate) fn cell_column_at(&self, tile: usize, byte: usize) -> Option<u32> {
        let tile_pieces = self.pieces(tile)?;
        let (p_idx, p_start, rec) = self.tree.piece_at_byte(byte)?;
        if !tile_pieces.contains(&p_idx) {
            return None;
        }
        let is_cell_rule = |r_raw: u16| {
            self.table
                .spec_of(RuleId(r_raw))
                .and_then(|s| s.block)
                .is_some_and(|b| {
                    (b.peer_kind)(ElemState {
                        rule: RuleId(r_raw),
                        ..ElemState::default()
                    }) == BlockPeerKind::TableCell
                })
        };
        let table_cols_opt = rec.active_table_cols(self.table);
        if table_cols_opt.is_none() && !rec.entry_state().mid_row() && rec.skeleton.row_cells == 0 {
            return None;
        }
        let rec_len = rec.piece_bytes();
        let base_cols = self.tree.cells_before(p_idx);
        let rel_byte = byte.saturating_sub(p_start);
        let mut local_col = 0usize;
        let mut open_cell_start: Option<usize> = rec.entry_state().mid_cell_slice().then_some(0);
        let mut found_col: Option<usize> = None;
        let mut cell_starts: Vec<usize> = Vec::new();

        for trec in &rec.skeleton.block_tape {
            if trec.tag == RecTag::ENTER && is_cell_rule(trec.rule_or_depth) {
                let s = trec.rel_start as usize;
                cell_starts.push(p_start + s);
                open_cell_start = Some(s);
            } else if trec.tag == RecTag::EXIT
                && (trec.flag & EXIT_BEFORE_PIECE) == 0
                && is_cell_rule(trec.rule_or_depth)
            {
                if let Some(s) = open_cell_start.take() {
                    let e = (trec.rel_end as usize).min(rec_len);
                    let col = base_cols + local_col;
                    if found_col.is_none()
                        && table_cols_opt.is_none_or(|max_c| col < max_c)
                        && ((s < e && s <= rel_byte && rel_byte < e) || (s == e && rel_byte == s))
                    {
                        found_col = Some(col);
                    }
                    local_col += 1;
                }
            }
        }
        if let Some(s) = open_cell_start {
            let e = rec_len;
            let col = base_cols + local_col;
            if found_col.is_none()
                && table_cols_opt.is_none_or(|max_c| col < max_c)
                && ((s < e && s <= rel_byte && rel_byte < e) || (s == e && rel_byte == s))
            {
                found_col = Some(col);
            }
            local_col += 1;
        }
        if rec.entry_state().mid_row() || local_col > 0 {
            if let Some(max_cols) = table_cols_opt {
                let row_end = self.find_row_end_byte(p_idx);
                if p_start < row_end
                    && p_start + rec_len >= row_end
                    && base_cols + local_col < max_cols
                {
                    let row_floor = self.find_row_start_byte(p_idx);
                    let pad_start = row_end.saturating_sub(1).max(row_floor);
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
        let mut saw_table_ev = first_rec.active_table_cols(self.table).is_some();
        let mut cur_d = first_rec.entry_state().container_depth();
        for trec in &first_rec.skeleton.block_tape {
            if !matches!(trec.tag, RecTag::ENTER | RecTag::EXIT) {
                continue;
            }
            let has_state_link = trec.tag == RecTag::ENTER || (trec.flag & EXIT_FOLDED) != 0;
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
                saw_table_ev = true;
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
        if !saw_table_ev {
            return None;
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
        for trec in &o_rec.skeleton.block_tape {
            if trec.tag == RecTag::ENTER {
                let st = o_rec
                    .skeleton
                    .block_aux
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
        let mut delim_holes = HoleList::new();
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
            &o_rec.skeleton.block_aux,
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
        let open_tail = self
            .tree
            .piece_item(pieces.end - 1)
            .is_some_and(|r| r.exit_state().mid_cell_slice());
        let row_sub: RowCells = self.tree.sum_as(pieces);
        let take_cols = (row_sub.cells + usize::from(open_tail)).max(1);
        let cols = col_fn(&view, st, start_col..start_col.saturating_add(take_cols));
        let total_hint = st.word_a as usize;
        let lo = if cols.is_empty() && total_hint > 0 {
            start_col.min(total_hint)
        } else {
            start_col
        };
        Some((narrow_wide(lo), cols))
    }

    /// Extracts enclosing container and multi-tile peer shells at `piece_idx` through `scopes`.
    #[allow(clippy::too_many_lines)]
    pub(crate) fn extract_tile_shells(
        &self,
        piece_idx: usize,
        scopes: &mut impl ScopeCache,
    ) -> Vec<ShellItem> {
        let Some((piece_start, rec)) = self.tree.piece_at(piece_idx) else {
            return Vec::new();
        };
        let mut items: Vec<ShellItem> = Vec::new();

        let is_multi_tile = |sc: &ScopeWindowInfo| -> bool {
            if sc.end_piece.saturating_sub(sc.start_piece) <= 1 {
                return false;
            }
            self.tree.tile_of(sc.start_piece) != self.tree.tile_of(sc.end_piece - 1)
        };

        let check_containers = collect_piece_containers(self.table, rec);

        for &(d, c_st) in &check_containers {
            let Some(bh) = self.table.spec_of(c_st.rule).and_then(|s| s.block) else {
                continue;
            };
            let cont_sc = scopes.cont_scope(self.tree, self.table, piece_idx, d, self.doc_span_end);
            let cont_multi_piece = cont_sc
                .as_ref()
                .is_some_and(|s| s.end_piece.saturating_sub(s.start_piece) > 1);
            if let Some(wrap_fn) = bh.wrap_shell {
                if let Some(group) =
                    scopes.peer_scope(self.tree, self.table, piece_idx, d, self.doc_span_end)
                {
                    if let Some(op_rec) = self.tree.piece_item(group.start_piece) {
                        let first_st = find_enter_state_at_depth(
                            self.table,
                            op_rec.entry_state().container_depth(),
                            (&op_rec.skeleton.block_tape, &op_rec.skeleton.block_aux),
                            d,
                            c_st.rule,
                        )
                        .map_or(c_st, |(_, s)| s);
                        let mut shell =
                            Node::new(wrap_fn(first_st, !group.loose), Bounds::new(0, 0));
                        shell.anchor = resolve_anchor_in_tree(self.tree, self.table, &group);
                        items.push(ShellItem {
                            opener_owner: op_rec.owner_id,
                            bounds: group.bounds,
                            spans_multiple_tiles: cont_multi_piece || is_multi_tile(&group),
                            head: NodeHead {
                                shell,
                                slot: 0,
                                closed: true,
                                opener: None,
                            },
                            table_state: None,
                        });
                    }
                }
            }
            if matches!((bh.peer_kind)(c_st), BlockPeerKind::DefBody) {
                if let Some(def_sc) =
                    scopes.def_scope(self.tree, self.table, piece_idx, d, self.doc_span_end)
                {
                    if let Some(op_rec) = self.tree.piece_item(def_sc.start_piece) {
                        let shell = Node::new(
                            Kind::Definition {
                                term: Vec::new(),
                                bodies: Vec::new(),
                                compact: def_sc.def_compact,
                            },
                            Bounds::new(0, 0),
                        );
                        items.push(ShellItem {
                            opener_owner: op_rec.owner_id,
                            bounds: def_sc.bounds,
                            spans_multiple_tiles: cont_multi_piece || is_multi_tile(&def_sc),
                            head: NodeHead {
                                shell,
                                slot: def_sc.def_body_slot,
                                closed: true,
                                opener: None,
                            },
                            table_state: None,
                        });
                    }
                }
                continue;
            }
            if let Some(sc) = cont_sc {
                if let Some((op_start, op_rec)) = self.tree.piece_at(sc.start_piece) {
                    if let Some(built) = build_shell_from_opener(
                        self.tree,
                        self.text,
                        self.table,
                        (op_start, op_rec),
                        (d, c_st),
                        &sc,
                    ) {
                        items.push(ShellItem {
                            opener_owner: op_rec.owner_id,
                            bounds: sc.bounds,
                            spans_multiple_tiles: cont_multi_piece || is_multi_tile(&sc),
                            head: built.0,
                            table_state: built.1,
                        });
                    }
                }
            }
        }

        let cands_d = check_containers.last().map_or(0, |&(d, _)| d + 1);
        let leaf_d = rec.exit_state().container_depth().max(cands_d);
        let had_cont = check_containers.iter().any(|&(cd, _)| cd == leaf_d);
        let head_peer =
            scopes.peer_scope(self.tree, self.table, piece_idx, leaf_d, self.doc_span_end);
        let need_tail_peer =
            rec.skeleton.scope.blocks > 1 || rec.skeleton.balance != Balance::default();
        let tail_peer = need_tail_peer
            .then(|| {
                scopes.tail_peer_scope(self.tree, self.table, piece_idx, leaf_d, self.doc_span_end)
            })
            .flatten()
            .filter(|tp_item| {
                head_peer
                    .as_ref()
                    .is_none_or(|hp| hp.bounds != tp_item.bounds)
            });
        for group in [head_peer, tail_peer].into_iter().flatten() {
            let is_multi_piece = group.end_piece.saturating_sub(group.start_piece) > 1;
            if is_multi_tile(&group) || is_multi_piece {
                if let Some((op_start, op_rec)) = self.tree.piece_at(group.start_piece) {
                    let present = items
                        .iter()
                        .any(|it| it.opener_owner == op_rec.owner_id && it.bounds == group.bounds);
                    if present {
                        continue;
                    }
                    let rel_s = group.bounds.start.saturating_sub(op_start);
                    if let Some(l_st) = find_flow_state_at_depth(self.table, op_rec, leaf_d, rel_s)
                    {
                        let l_spec = self.table.spec_of(l_st.rule);
                        let is_cont = l_spec.is_some_and(|s| s.phase == Phase::Container);
                        let l_pk = l_spec.and_then(|s| s.block).map(|b| (b.peer_kind)(l_st));
                        if matches!(
                            l_pk,
                            Some(BlockPeerKind::RawLines {
                                fenced: false,
                                closer_mask: 0,
                                ..
                            })
                        ) && group.start_piece < piece_idx
                            && group.bounds.end <= piece_start
                        {
                            continue;
                        }
                        let is_table = matches!(l_pk, Some(BlockPeerKind::Table { .. }));
                        if !is_multi_tile(&group) && !is_table {
                            continue;
                        }
                        if let Some(wrap_fn) =
                            l_spec.and_then(|s| s.block).and_then(|b| b.wrap_shell)
                        {
                            let mut shell =
                                Node::new(wrap_fn(l_st, !group.loose), Bounds::new(0, 0));
                            shell.anchor = resolve_anchor_in_tree(self.tree, self.table, &group);
                            items.push(ShellItem {
                                opener_owner: op_rec.owner_id,
                                bounds: group.bounds,
                                spans_multiple_tiles: true,
                                head: NodeHead {
                                    shell,
                                    slot: 0,
                                    closed: true,
                                    opener: None,
                                },
                                table_state: None,
                            });
                        } else if !(is_cont
                            && (had_cont || !group.anchored || group.start_piece >= piece_idx))
                        {
                            if let Some(built) = build_shell_from_opener(
                                self.tree,
                                self.text,
                                self.table,
                                (op_start, op_rec),
                                (leaf_d, l_st),
                                &group,
                            ) {
                                items.push(ShellItem {
                                    opener_owner: op_rec.owner_id,
                                    bounds: group.bounds,
                                    spans_multiple_tiles: true,
                                    head: built.0,
                                    table_state: built.1,
                                });
                            }
                        }
                    }
                }
            }
        }

        items
    }
}

/// Checks whether enclosing container opener shapes and tail-token extent coverage match across `(old_view, old_tp)` and `(new_view, new_tp)`.
#[allow(clippy::too_many_lines)]
pub(crate) fn same_tile_opener_form<S: ScopeCache>(
    (old_view, old_tp, old_scopes): (&PartView<'_>, Range<usize>, &mut S),
    (new_view, new_tp, new_scopes): (&PartView<'_>, Range<usize>, &mut S),
) -> bool {
    let table = new_view.table;
    let shape_form = |scopes: &mut S,
                      view: &PartView<'_>,
                      tp: Range<usize>|
     -> Vec<(u8, u16, bool, bool, bool, bool, bool)> {
        let tree = view.tree;
        let span_end = view.doc_span_end;
        let Some((tile_start, first)) = tree.piece_at(tp.start) else {
            return Vec::new();
        };
        let tile_end = tree
            .piece_at(tp.end.saturating_sub(1))
            .map_or(0, |(s, r)| s + r.piece_bytes());
        let cands = collect_piece_containers(table, first);

        let mut form = Vec::new();
        for &(d, st) in &cands {
            let mut is_fenced = false;
            let cont_sc = scopes.cont_scope(tree, table, tp.start, d, span_end);
            let cont_multi_piece = cont_sc
                .as_ref()
                .is_some_and(|s| s.end_piece.saturating_sub(s.start_piece) > 1);
            if let Some(bh) = table.spec_of(st.rule).and_then(|s| s.block) {
                let pk = (bh.peer_kind)(st);
                is_fenced = matches!(
                    pk,
                    BlockPeerKind::FencedBox { .. } | BlockPeerKind::RawLines { fenced: true, .. }
                );
                if bh.wrap_shell.is_some() {
                    if let Some(group) = scopes.peer_scope(tree, table, tp.start, d, span_end) {
                        let multi = cont_multi_piece
                            || group.start_piece < tp.start
                            || group.end_piece > tp.end;
                        if multi {
                            form.push((
                                1,
                                st.rule.0,
                                group.start_piece == tp.start,
                                true,
                                false,
                                group.bounds.end >= tile_end,
                                false,
                            ));
                        }
                    }
                }
                if matches!(pk, BlockPeerKind::DefBody) {
                    if let Some(def_sc) = scopes.def_scope(tree, table, tp.start, d, span_end) {
                        let multi = cont_multi_piece
                            || def_sc.start_piece < tp.start
                            || def_sc.end_piece > tp.end;
                        if multi {
                            form.push((
                                4,
                                st.rule.0,
                                def_sc.start_piece == tp.start,
                                true,
                                false,
                                def_sc.bounds.end >= tile_end,
                                false,
                            ));
                        }
                    }
                    continue;
                }
            }
            if let Some(sc) = cont_sc {
                let multi = cont_multi_piece || sc.start_piece < tp.start || sc.end_piece > tp.end;
                let opens_here = sc.start_piece == tp.start;
                if multi || is_fenced {
                    form.push((
                        2,
                        st.rule.0,
                        opens_here,
                        multi,
                        opens_here && is_fenced && sc.sealed,
                        if multi {
                            sc.bounds.end >= tile_end
                        } else {
                            false
                        },
                        false,
                    ));
                }
            }
        }

        let last_p = tp.end.saturating_sub(1);
        let cands_d = cands.last().map_or(0, |&(d, _)| d + 1);
        let head_d = first.exit_state().container_depth().max(cands_d);
        let last_cands_d = tree.piece_item(last_p).map_or(cands_d, |r| {
            collect_piece_containers(table, r)
                .last()
                .map_or(0, |&(d, _)| d + 1)
        });
        let tail_d = tree.piece_item(last_p).map_or(head_d, |r| {
            r.exit_state().container_depth().max(last_cands_d)
        });
        let head_peer = scopes.peer_scope(tree, table, tp.start, head_d, span_end);
        let need_tail_peer = last_p != tp.start
            || head_d != tail_d
            || first.skeleton.scope.blocks > 1
            || first.skeleton.balance != Balance::default();
        let tail_peer = need_tail_peer
            .then(|| scopes.tail_peer_scope(tree, table, last_p, tail_d, span_end))
            .flatten()
            .filter(|tp_item| {
                head_peer
                    .as_ref()
                    .is_none_or(|hp| hp.bounds != tp_item.bounds)
            });
        for (slot_tag, scope_d, group) in [(3u8, head_d, head_peer), (5u8, tail_d, tail_peer)] {
            let Some(group) = group else {
                continue;
            };
            let anchor_rec = if slot_tag == 5 {
                tree.piece_item(last_p).unwrap_or(first)
            } else {
                first
            };
            let flow_st = tree
                .piece_at(group.start_piece)
                .and_then(|(op_s, op_r)| {
                    find_flow_state_at_depth(
                        table,
                        op_r,
                        scope_d,
                        group.bounds.start.saturating_sub(op_s),
                    )
                })
                .or_else(|| find_flow_state_at_depth(table, anchor_rec, scope_d, 0))
                .or_else(|| {
                    let a_es = anchor_rec.entry_state();
                    (a_es.container_depth() == scope_d
                        && anchor_rec.skeleton.kept_depth >= scope_d
                        && !piece_exited_inherited_leaf_before(anchor_rec))
                    .then(|| a_es.tape_leaf().map(|(st, _)| st))
                    .flatten()
                });
            let is_flow_cont = flow_st.is_some_and(|st| {
                table
                    .spec_of(st.rule)
                    .is_some_and(|s| s.phase == Phase::Container)
            });
            if is_flow_cont && cands.iter().any(|&(cd, _)| cd == scope_d) {
                continue;
            }
            let flow_pk = flow_st.and_then(|st| {
                table
                    .spec_of(st.rule)
                    .and_then(|s| s.block)
                    .map(|b| (b.peer_kind)(st))
            });
            let is_multi_piece_table = matches!(flow_pk, Some(BlockPeerKind::Table { .. }))
                && group.end_piece.saturating_sub(group.start_piece) > 1;
            let multi =
                group.start_piece < tp.start || group.end_piece > tp.end || is_multi_piece_table;
            let sealed_matters = matches!(
                flow_pk,
                Some(
                    BlockPeerKind::FencedBox { .. } | BlockPeerKind::RawLines { fenced: true, .. }
                )
            );
            let depends_on_end = match flow_pk {
                Some(BlockPeerKind::ProseLines { .. }) => true,
                Some(BlockPeerKind::RawLines {
                    fenced: false,
                    closer_mask,
                    ..
                }) => {
                    (closer_mask & CloserMask::BLANK_LINE) != 0
                        && tree
                            .records(tp.start)
                            .take(tp.len())
                            .any(|r| r.skeleton.ended_with_blank || r.skeleton.piece_no_eol == 0)
                }
                _ => false,
            };
            if multi || (slot_tag == 3 && sealed_matters) {
                let opens_here = group.start_piece >= tp.start && group.start_piece < tp.end;
                if matches!(
                    flow_pk,
                    Some(BlockPeerKind::RawLines {
                        fenced: false,
                        closer_mask: 0,
                        ..
                    })
                ) && !opens_here
                    && group.bounds.end <= tile_start
                {
                    continue;
                }
                let flow_rule = flow_st.map_or(0, |s| s.rule.0);
                let covers_tile_end = if multi {
                    group.bounds.end >= tile_end
                } else {
                    false
                };
                let depends_on_content_after = matches!(
                    flow_pk,
                    Some(BlockPeerKind::RawLines {
                        fenced: false,
                        closer_mask: 0,
                        ..
                    })
                ) && tree
                    .records(tp.start)
                    .take(tp.len())
                    .any(|r| r.skeleton.ended_with_blank || !r.skeleton.has_concrete_raw_content());
                let content_covers_end = if multi && depends_on_content_after {
                    group.content_end > tile_end
                } else {
                    false
                };
                form.push((
                    slot_tag,
                    flow_rule,
                    opens_here,
                    if depends_on_end {
                        group.end_piece > tp.end
                    } else {
                        multi
                    },
                    opens_here && sealed_matters && group.sealed,
                    covers_tile_end,
                    content_covers_end,
                ));
            }
        }
        form
    };
    shape_form(old_scopes, old_view, old_tp) == shape_form(new_scopes, new_view, new_tp)
}

pub(crate) fn same_multi_tile_shells(old_shells: &[ShellItem], new_shells: &[ShellItem]) -> bool {
    let old_multi: Vec<&ShellItem> = old_shells
        .iter()
        .filter(|it| it.spans_multiple_tiles)
        .collect();
    let new_multi: Vec<&ShellItem> = new_shells
        .iter()
        .filter(|it| it.spans_multiple_tiles)
        .collect();
    old_multi.len() == new_multi.len()
        && old_multi
            .iter()
            .zip(&new_multi)
            .all(|(om, nm)| same_shell_form(&om.head, &nm.head))
}

fn is_tile_path_head(
    tree: &TileTree,
    tile_bounds: Bounds,
    tp: &Range<usize>,
    head: &PlanHead,
) -> bool {
    if head.bounds.start < tile_bounds.start || head.bounds.end > tile_bounds.end {
        return true;
    }
    if tp.end > tp.start + 1
        && (head.is_frame
            || matches!(
                head.shown.shell.kind,
                Kind::List { .. }
                    | Kind::DefinitionList { .. }
                    | Kind::Definition { .. }
                    | Kind::Table { .. }
            ))
        && head.bounds.start < head.bounds.end
    {
        let p_lo = tree.piece_at_byte(head.bounds.start).map(|(p, _, _)| p);
        let p_hi = tree.piece_at_byte(head.bounds.end - 1).map(|(p, _, _)| p);
        return p_lo != p_hi;
    }
    false
}

type DelimMarkRec = (RecTag, u8, u16, usize, usize);

fn collect_delim_marks(view: &PartView<'_>, pieces: &Range<usize>) -> Option<Vec<DelimMarkRec>> {
    let mut delim_mask = 0u64;
    let mut block_mask = 0u64;
    let mut mask_all = true;
    for sp in view.table.rules_in(Phase::Delimiter) {
        if u32::from(sp.id.0) < 64 {
            delim_mask |= 1u64 << sp.id.0;
        } else {
            mask_all = false;
        }
    }
    for ph in [
        Phase::Envelope,
        Phase::Container,
        Phase::FlowLeaf,
        Phase::ContentDef,
    ] {
        for sp in view.table.rules_in(ph) {
            if u32::from(sp.id.0) < 64 {
                block_mask |= 1u64 << sp.id.0;
            } else {
                mask_all = false;
            }
        }
    }
    let mut out: Vec<DelimMarkRec> = Vec::new();
    let mut rel_base = 0usize;
    for (rec, vt) in view.tree.records_with_tag(pieces.start).take(pieces.len()) {
        if vt.as_spec().is_some()
            || rec.has_inline_sidecar(view.table)
            || !rec.skeleton.rel_holes.is_empty()
        {
            return None;
        }
        for trec in &rec.tape {
            let raw_id = trec.rule_or_depth;
            if raw_id == 0 {
                continue;
            }
            let (is_delim, is_block) = if u32::from(raw_id) < 64 && mask_all {
                let bit = 1u64 << raw_id;
                ((delim_mask & bit) != 0, (block_mask & bit) != 0)
            } else {
                let Some(sp) = view.table.spec_of(RuleId(raw_id)) else {
                    continue;
                };
                (
                    sp.phase == Phase::Delimiter,
                    matches!(
                        sp.phase,
                        Phase::Envelope | Phase::Container | Phase::FlowLeaf | Phase::ContentDef
                    ),
                )
            };
            if is_block && trec.tag.as_delimiter().is_some() {
                return None;
            }
            if !is_delim || (trec.flag & EXIT_FOLDED) != 0 {
                continue;
            }
            let rs = rel_base + trec.rel_start as usize;
            let re = rel_base + trec.rel_end as usize;
            let clean_bits = trec.flag & !SPLIT_CONT_LEAF;
            if (trec.flag & SPLIT_CONT_LEAF) != 0
                && (trec.tag.as_delimiter().is_some()
                    || trec.tag == RecTag::SPACE
                    || trec.tag == RecTag::LITERAL)
            {
                if let Some(prev) = out.last_mut() {
                    if prev.0 == trec.tag
                        && prev.1 == clean_bits
                        && prev.2 == trec.rule_or_depth
                        && prev.4 == rs
                    {
                        prev.4 = re;
                        continue;
                    }
                }
            }
            let (norm_s, norm_e) = if trec.tag == RecTag::ENTER {
                (rs, rs)
            } else if trec.tag == RecTag::EXIT {
                (re, re)
            } else {
                (rs, re)
            };
            out.push((trec.tag, clean_bits, trec.rule_or_depth, norm_s, norm_e));
        }
        rel_base += rec.piece_bytes();
    }
    Some(out)
}

fn common_inline_seed_bound(
    (old_view, old_tp, old_pieces): (&PartView<'_>, &Range<usize>, &Range<usize>),
    (new_view, new_tp, new_pieces): (&PartView<'_>, &Range<usize>, &Range<usize>),
) -> Option<(usize, u32, u32, usize)> {
    let old_open = old_view
        .tree
        .inline_open_before(old_tp.start, old_pieces.start);
    let new_open = new_view
        .tree
        .inline_open_before(new_tp.start, new_pieces.start);
    if old_open != new_open {
        return None;
    }
    let old_bal = old_view.tree.inline_balance_in(old_pieces.clone());
    let new_bal = new_view.tree.inline_balance_in(new_pieces.clone());
    let max_closes = old_bal.closes.max(new_bal.closes) as usize;
    Some((old_open, old_bal.closes, new_bal.closes, max_closes + 1))
}

/// Checks whether sub-windows `old_win` of `old_tp` and `new_win` of `new_tp` produce identical
/// tile-own structure (openers, cut heads, AST nodes, verbatim piece, and tokens) via [`PartView`].
pub(crate) fn same_window_read(
    (old_view, old_tile_bounds, old_tp, old_win): (
        &PartView<'_>,
        Bounds,
        &Range<usize>,
        Range<usize>,
    ),
    (new_view, new_tile_bounds, new_tp, new_win): (
        &PartView<'_>,
        Bounds,
        &Range<usize>,
        Range<usize>,
    ),
) -> bool {
    let old_part = PartSlice { pieces: old_win };
    let new_part = PartSlice { pieces: new_win };
    let Some((old_open, old_closes, new_closes, keep_seeds)) = common_inline_seed_bound(
        (old_view, old_tp, &old_part.pieces),
        (new_view, new_tp, &new_part.pieces),
    ) else {
        return false;
    };
    let mut omit_delims = false;
    let mut eff_seeds = keep_seeds;
    if keep_seeds > 1
        && old_view
            .tree
            .non_delim_open_before(old_tp.start, old_part.pieces.start)
            == 0
        && new_view
            .tree
            .non_delim_open_before(new_tp.start, new_part.pieces.start)
            == 0
        && old_view
            .tree
            .non_delim_open_before(old_tp.start, old_part.pieces.end)
            == 0
        && new_view
            .tree
            .non_delim_open_before(new_tp.start, new_part.pieces.end)
            == 0
    {
        if let (Some(old_marks), Some(new_marks)) = (
            collect_delim_marks(old_view, &old_part.pieces),
            collect_delim_marks(new_view, &new_part.pieces),
        ) {
            if old_closes != new_closes || old_marks != new_marks {
                return false;
            }
            if old_open > old_closes as usize {
                let same_lead = (old_part.pieces.start - old_tp.start)
                    == (new_part.pieces.start - new_tp.start)
                    && (old_part.pieces.start == old_tp.start
                        || old_view
                            .tree
                            .same_seal(
                                old_tp.start..old_part.pieces.start,
                                new_view.tree,
                                new_tp.start..new_part.pieces.start,
                            )
                            .1);
                if !same_lead {
                    let old_outer = old_view.tree.outer_inline_state_at_skip(
                        old_view.table,
                        old_tp.start,
                        old_part.pieces.start,
                        old_closes,
                    );
                    let new_outer = new_view.tree.outer_inline_state_at_skip(
                        new_view.table,
                        new_tp.start,
                        new_part.pieces.start,
                        new_closes,
                    );
                    if old_outer != new_outer {
                        return false;
                    }
                }
            }
            omit_delims = true;
            eff_seeds = 0;
        }
    }
    let (Some(mut old_plan), Some(mut new_plan)) = (
        old_view.plan_part_with_limit(
            old_part.clone(),
            TextMode::Clipped,
            Some(eff_seeds),
            omit_delims,
            Some(old_tp),
        ),
        new_view.plan_part_with_limit(
            new_part.clone(),
            TextMode::Clipped,
            Some(eff_seeds),
            omit_delims,
            Some(new_tp),
        ),
    ) else {
        return false;
    };
    let old_base = old_plan.bounds.start;
    let new_base = new_plan.bounds.start;
    if (old_plan.bounds.end - old_base) != (new_plan.bounds.end - new_base)
        || (old_base.saturating_sub(old_tile_bounds.start))
            != (new_base.saturating_sub(new_tile_bounds.start))
        || old_plan.heads.len() != new_plan.heads.len()
    {
        return false;
    }

    for (oh, nh) in old_plan.heads.iter().zip(&new_plan.heads) {
        let o_op = oh
            .shown
            .opener
            .map(|op| (local_bounds(op.bounds, old_base), op.head_nodes));
        let n_op = nh
            .shown
            .opener
            .map(|op| (local_bounds(op.bounds, new_base), op.head_nodes));
        if o_op != n_op {
            return false;
        }
        let o_path = is_tile_path_head(old_view.tree, old_tile_bounds, old_tp, oh);
        let n_path = is_tile_path_head(new_view.tree, new_tile_bounds, new_tp, nh);
        if o_path != n_path {
            return false;
        }
        if o_path {
            if !same_shell_form(&oh.shown, &nh.shown) {
                return false;
            }
        } else if oh.shown.shell.kind != nh.shown.shell.kind
            || oh.shown.shell.anchor != nh.shown.shell.anchor
            || oh.shown.shell.attributes != nh.shown.shell.attributes
            || oh.shown.slot != nh.shown.slot
            || oh.shown.closed != nh.shown.closed
        {
            return false;
        }
    }

    let o_piece = old_plan
        .piece
        .as_ref()
        .map(|p| (local_bounds(p.bounds, old_base), p.literal.as_str()));
    let n_piece = new_plan
        .piece
        .as_ref()
        .map(|p| (local_bounds(p.bounds, new_base), p.literal.as_str()));
    if o_piece != n_piece {
        return false;
    }

    let old_saved = relativize_nodes_saved(&mut old_plan.nodes, old_base);
    let new_saved = relativize_nodes_saved(&mut new_plan.nodes, new_base);
    if old_plan.nodes != new_plan.nodes {
        return false;
    }
    restore_node_spans(&mut old_plan.nodes, &old_saved);
    restore_node_spans(&mut new_plan.nodes, &new_saved);

    let (Some(old_toks), Some(new_toks)) = (
        old_view.tokens_of_part(&old_part, &old_plan),
        new_view.tokens_of_part(&new_part, &new_plan),
    ) else {
        return false;
    };
    if old_toks.len() != new_toks.len() {
        return false;
    }
    for (ot, nt) in old_toks.iter().zip(&new_toks) {
        if local_bounds(ot.bounds, old_base) != local_bounds(nt.bounds, new_base)
            || ot.class != nt.class
            || ot.owner != nt.owner
        {
            return false;
        }
    }
    true
}

/// Checks whether a boundary piece `old_piece` vs `new_piece` sees identical `cut_heads`
/// (`path[whole_depth..]`) and part-local tokens in `O(log B + 1 piece)` without copying text literals.
pub(crate) fn same_cut_heads(
    (old_view, old_tile_bounds, old_tp, old_piece): (&PartView<'_>, Bounds, &Range<usize>, usize),
    (new_view, new_tile_bounds, new_tp, new_piece): (&PartView<'_>, Bounds, &Range<usize>, usize),
) -> bool {
    let old_span = old_piece..old_piece + 1;
    let new_span = new_piece..new_piece + 1;
    let old_open = old_view
        .tree
        .inline_open_before(old_tp.start, old_span.start);
    let new_open = new_view
        .tree
        .inline_open_before(new_tp.start, new_span.start);
    if old_open != new_open {
        return false;
    }
    let omit_delim_frames = old_view
        .tree
        .same_seal(old_span.clone(), new_view.tree, new_span.clone())
        .1
        && old_view
            .tree
            .non_delim_open_before(old_tp.start, old_span.start)
            == 0
        && new_view
            .tree
            .non_delim_open_before(new_tp.start, new_span.start)
            == 0
        && old_view
            .tree
            .non_delim_open_before(old_tp.start, old_span.end)
            == 0
        && new_view
            .tree
            .non_delim_open_before(new_tp.start, new_span.end)
            == 0;
    let keep_seeds = if omit_delim_frames {
        0
    } else {
        let old_bal = old_view.tree.inline_balance_in(old_span.clone());
        let new_bal = new_view.tree.inline_balance_in(new_span.clone());
        (old_bal.closes.max(new_bal.closes) as usize) + 1
    };
    let old_part = PartSlice { pieces: old_span };
    let new_part = PartSlice { pieces: new_span };
    let (Some(mut old_plan), Some(mut new_plan)) = (
        old_view.plan_part_with_limit(
            old_part.clone(),
            TextMode::OmitText,
            Some(keep_seeds),
            omit_delim_frames,
            Some(old_tp),
        ),
        new_view.plan_part_with_limit(
            new_part.clone(),
            TextMode::OmitText,
            Some(keep_seeds),
            omit_delim_frames,
            Some(new_tp),
        ),
    ) else {
        return false;
    };
    let old_base = old_plan.bounds.start;
    let new_base = new_plan.bounds.start;
    let old_cuts: Vec<&PlanHead> = old_plan
        .heads
        .iter()
        .filter(|h| !is_tile_path_head(old_view.tree, old_tile_bounds, old_tp, h))
        .collect();
    let new_cuts: Vec<&PlanHead> = new_plan
        .heads
        .iter()
        .filter(|h| !is_tile_path_head(new_view.tree, new_tile_bounds, new_tp, h))
        .collect();
    if old_cuts.len() != new_cuts.len() {
        return false;
    }
    for (oh, nh) in old_cuts.into_iter().zip(new_cuts) {
        let o_op = oh
            .shown
            .opener
            .map(|op| (local_bounds(op.bounds, old_base), op.head_nodes));
        let n_op = nh
            .shown
            .opener
            .map(|op| (local_bounds(op.bounds, new_base), op.head_nodes));
        if o_op != n_op
            || oh.shown.shell.kind != nh.shown.shell.kind
            || oh.shown.shell.anchor != nh.shown.shell.anchor
            || oh.shown.shell.attributes != nh.shown.shell.attributes
            || oh.shown.slot != nh.shown.slot
            || oh.shown.closed != nh.shown.closed
        {
            return false;
        }
    }
    let o_piece = old_plan
        .piece
        .as_ref()
        .map(|p| local_bounds(p.bounds, old_base));
    let n_piece = new_plan
        .piece
        .as_ref()
        .map(|p| local_bounds(p.bounds, new_base));
    if o_piece != n_piece {
        return false;
    }
    let old_saved = relativize_nodes_saved(&mut old_plan.nodes, old_base);
    let new_saved = relativize_nodes_saved(&mut new_plan.nodes, new_base);
    if old_plan.nodes != new_plan.nodes {
        return false;
    }
    if omit_delim_frames
        && old_plan.heads.len() == new_plan.heads.len()
        && !piece_has_block_delim(new_view, new_piece)
    {
        let heads_match_tokens = old_plan.heads.iter().zip(&new_plan.heads).all(|(oh, nh)| {
            local_bounds(oh.bounds, old_base) == local_bounds(nh.bounds, new_base)
                && local_bounds(oh.extent, old_base) == local_bounds(nh.extent, new_base)
                && oh.rule == nh.rule
                && oh.is_frame == nh.is_frame
                && oh.is_fenced == nh.is_fenced
                && oh.shown.closed == nh.shown.closed
                && oh.shown.opener.is_some() == nh.shown.opener.is_some()
                && matches!(oh.shown.shell.kind, Kind::HtmlBlock { .. })
                    == matches!(nh.shown.shell.kind, Kind::HtmlBlock { .. })
        });
        if heads_match_tokens {
            return true;
        }
    }
    restore_node_spans(&mut old_plan.nodes, &old_saved);
    restore_node_spans(&mut new_plan.nodes, &new_saved);
    let (Some(old_toks), Some(new_toks)) = (
        old_view.tokens_of_part(&old_part, &old_plan),
        new_view.tokens_of_part(&new_part, &new_plan),
    ) else {
        return false;
    };
    if old_toks.len() != new_toks.len() {
        return false;
    }
    for (ot, nt) in old_toks.iter().zip(&new_toks) {
        if local_bounds(ot.bounds, old_base) != local_bounds(nt.bounds, new_base)
            || ot.class != nt.class
            || ot.owner != nt.owner
        {
            return false;
        }
    }
    true
}

fn piece_has_block_delim(view: &PartView<'_>, piece_idx: usize) -> bool {
    let Some(rec) = view.tree.piece_item(piece_idx) else {
        return false;
    };
    rec.skeleton.block_tape.iter().any(|tr| {
        tr.rule_or_depth != 0
            && tr.tag.as_delimiter().is_some()
            && view
                .table
                .spec_of(RuleId(tr.rule_or_depth))
                .is_some_and(|sp| {
                    matches!(
                        sp.phase,
                        Phase::Envelope | Phase::Container | Phase::FlowLeaf | Phase::ContentDef
                    )
                })
    })
}

fn relativize_nodes_saved(nodes: &mut [Node], base: usize) -> Vec<Bounds> {
    let mut saved = Vec::new();
    let mut stack: Vec<&mut Node> = nodes.iter_mut().collect();
    while let Some(node) = stack.pop() {
        saved.push(node.span);
        node.span = local_bounds(node.span, base);
        node.kind.each_mut(|ch| stack.push(ch));
    }
    saved
}

fn restore_node_spans(nodes: &mut [Node], saved: &[Bounds]) {
    let mut idx = 0usize;
    let mut stack: Vec<&mut Node> = nodes.iter_mut().collect();
    while let Some(node) = stack.pop() {
        node.span = saved[idx];
        idx += 1;
        node.kind.each_mut(|ch| stack.push(ch));
    }
}

fn collect_piece_containers(table: &PhaseTable, rec: &PieceRecord) -> Vec<(usize, ElemState)> {
    let entry = rec.entry_state();
    let entry_d = entry.container_depth();
    let kept_d = rec.skeleton.kept_depth.min(entry_d);
    let mut cands: Vec<(usize, ElemState)> = entry
        .containers
        .iter()
        .enumerate()
        .take(kept_d)
        .map(|(d, &(st, _))| (d, st))
        .collect();
    for (d, &(st, _)) in entry.containers.iter().enumerate().skip(kept_d) {
        let closed_inside = inherited_container_exit(rec, d)
            .is_some_and(|(er, _)| (er.flag & EXIT_BEFORE_PIECE) == 0 && er.rel_end > 0);
        if closed_inside {
            cands.push((d, st));
        }
    }
    if rec.exit_state().container_depth() > kept_d {
        for (d, &(st, _)) in rec.exit_state().containers.iter().enumerate().skip(kept_d) {
            if !cands
                .iter()
                .any(|&(cd, cst)| cd == d && cst.rule == st.rule)
            {
                cands.push((d, st));
            }
        }
    }
    let mut cur_d = entry_d;
    for trec in &rec.skeleton.block_tape {
        if trec.tag == RecTag::ENTER {
            let r_id = RuleId(trec.rule_or_depth);
            if table
                .spec_of(r_id)
                .is_some_and(|s| s.phase == Phase::Container)
            {
                let st = rec
                    .skeleton
                    .block_aux
                    .states
                    .get(trec.link as usize)
                    .copied()
                    .unwrap_or(ElemState {
                        rule: r_id,
                        ..ElemState::default()
                    });
                if !cands
                    .iter()
                    .any(|&(cd, cst)| cd == cur_d && cst.rule == st.rule)
                {
                    cands.push((cur_d, st));
                }
                cur_d += 1;
            }
        } else if trec.tag == RecTag::EXIT {
            let r_id = RuleId(trec.rule_or_depth);
            if table
                .spec_of(r_id)
                .is_some_and(|s| s.phase == Phase::Container)
            {
                cur_d = cur_d.saturating_sub(1);
            }
        }
    }
    cands
}

fn piece_exited_inherited_leaf_before(rec: &PieceRecord) -> bool {
    rec.entry_state().tape_leaf().is_some_and(|(st, _)| {
        rec.skeleton
            .block_tape
            .iter()
            .take_while(|tr| tr.tag != RecTag::ENTER && tr.tag != RecTag::HOST)
            .any(|tr| {
                tr.tag == RecTag::EXIT
                    && (tr.flag & EXIT_BEFORE_PIECE) != 0
                    && (tr.rule_or_depth == st.rule.0 || (tr.flag & EXIT_FOLDED) != 0)
            })
    })
}

fn find_enter_state_at_depth(
    table: &PhaseTable,
    entry_depth: usize,
    (tape, aux): (&[TapeRec], &TapeAux),
    scope_depth: usize,
    rule: RuleId,
) -> Option<(usize, ElemState)> {
    let mut cur_d = entry_depth;
    for (t_idx, trec) in tape.iter().enumerate() {
        if trec.tag == RecTag::ENTER {
            let r_id = RuleId(trec.rule_or_depth);
            if cur_d == scope_depth && r_id == rule {
                let st = aux
                    .states
                    .get(trec.link as usize)
                    .copied()
                    .unwrap_or(ElemState {
                        rule,
                        ..ElemState::default()
                    });
                return Some((t_idx, st));
            }
            if table
                .spec_of(r_id)
                .is_some_and(|s| s.phase == Phase::Container)
            {
                cur_d += 1;
            }
        } else if trec.tag == RecTag::EXIT {
            let r_id = RuleId(trec.rule_or_depth);
            if table
                .spec_of(r_id)
                .is_some_and(|s| s.phase == Phase::Container)
            {
                cur_d = cur_d.saturating_sub(1);
            }
        }
    }
    None
}

fn find_flow_state_at_depth(
    table: &PhaseTable,
    rec: &PieceRecord,
    scope_depth: usize,
    rel_start: usize,
) -> Option<ElemState> {
    let mut cur_d = rec.entry_state().container_depth();
    let mut non_cont_d = rec.entry_state().inherited_tape_leaves();
    let mut first_at_d: Option<ElemState> = None;
    let mut best_le: Option<ElemState> = None;
    for trec in &rec.skeleton.block_tape {
        if trec.tag == RecTag::ENTER {
            let st = rec
                .skeleton
                .block_aux
                .states
                .get(trec.link as usize)
                .copied()
                .unwrap_or(ElemState {
                    rule: RuleId(trec.rule_or_depth),
                    ..ElemState::default()
                });
            let spec = table.spec_of(st.rule);
            let role = spec.map_or(ElemRole::Block, |s| s.semantic.role);
            if cur_d == scope_depth
                && non_cont_d == 0
                && role != ElemRole::BlankLine
                && role != ElemRole::BlockSidecar
            {
                if first_at_d.is_none() {
                    first_at_d = Some(st);
                }
                let ts = trec.rel_start as usize;
                if ts == rel_start {
                    return Some(st);
                }
                if ts <= rel_start {
                    best_le = Some(st);
                }
            }
            if spec.is_some_and(|s| s.phase == Phase::Container) {
                cur_d += 1;
            } else {
                non_cont_d += 1;
            }
        } else if trec.tag == RecTag::EXIT {
            let r_id = RuleId(trec.rule_or_depth);
            if table
                .spec_of(r_id)
                .is_some_and(|s| s.phase == Phase::Container)
            {
                cur_d = cur_d.saturating_sub(1);
            } else {
                non_cont_d = non_cont_d.saturating_sub(1);
            }
        }
    }
    best_le.or(first_at_d)
}

pub(crate) fn resolve_anchor_in_tree(
    tree: &TileTree,
    table: &PhaseTable,
    sc: &ScopeWindowInfo,
) -> Option<String> {
    if !sc.anchored || sc.end_piece == 0 {
        return None;
    }
    let rec = tree.piece_item(sc.end_piece - 1)?;
    for st in rec.skeleton.block_aux.states.iter().rev() {
        let pk = table
            .spec_of(st.rule)
            .and_then(|s| s.block)
            .map(|b| (b.peer_kind)(*st));
        if matches!(pk, Some(BlockPeerKind::AnchorLine { .. })) {
            if let Some(txt) = rec.skeleton.block_aux.texts.get(st.aux as usize) {
                if !txt.is_empty() {
                    return Some(txt.to_string());
                }
            }
        }
    }
    None
}

/// Depth-accurate scanner resolving `(folded_state, folded_aux, anchor, attrs)` at `scope_depth`
/// from the final piece of `scope_info` (shared by [`PartView::plan_part_mode`] and [`build_shell_from_opener`]).
fn resolve_folded_sidecars_in_tree<'a>(
    tree: &'a TileTree,
    store: &TextStore,
    table: &PhaseTable,
    scope_info: &ScopeWindowInfo,
    scope_depth: usize,
    base_state: ElemState,
    win_pieces: Option<&Range<usize>>,
) -> (ElemState, Option<&'a TapeAux>, Option<String>, Attributes) {
    let mut final_state = base_state;
    let mut final_aux: Option<&'a TapeAux> = None;
    let mut anc = resolve_anchor_in_tree(tree, table, scope_info);
    let mut attrs = Attributes::default();
    if scope_info.end_piece == 0 {
        return (final_state, final_aux, anc, attrs);
    }
    let mut last_p = scope_info.end_piece - 1;
    if scope_info.anchored && last_p > scope_info.start_piece {
        let is_standalone_id = tree.piece_item(last_p).is_some_and(|r| {
            matches!(r.skeleton.scope.first, LeftBorder::Anchor { .. })
                && r.skeleton.scope.blocks == 1
        });
        if is_standalone_id {
            last_p -= 1;
        }
    }
    let skip_sidecars = win_pieces.is_some_and(|wp| wp.contains(&last_p));
    let Some((p_start, rec, p_tag)) = tree.piece_at_with_tag(last_p) else {
        return (final_state, final_aux, anc, attrs);
    };
    let (rec_tape, rec_aux) =
        if !skip_sidecars && p_tag.as_spec().is_none() && rec.cached_stats.has_host_sidecar {
            (&*rec.tape, &rec.aux)
        } else {
            (&*rec.skeleton.block_tape, &rec.skeleton.block_aux)
        };
    let base_is_cont = table
        .spec_of(base_state.rule)
        .is_some_and(|s| s.phase == Phase::Container);
    let base_is_prose = table
        .spec_of(base_state.rule)
        .and_then(|s| s.block)
        .is_some_and(|b| matches!((b.peer_kind)(base_state), BlockPeerKind::ProseLines { .. }));
    let mut cur_cont_d = rec.entry_state().container_depth();
    let mut has_inherited_leaf =
        rec.entry_state().tape_leaf().is_some() || rec.entry_state().inline_slice_state().is_some();
    let mut local_opens = 0usize;

    for (t_idx, trec) in rec_tape.iter().enumerate() {
        if matches!(trec.tag, RecTag::ENTER | RecTag::EXIT) {
            let is_inline_span = table.spec_of(RuleId(trec.rule_or_depth)).is_some_and(|s| {
                matches!(
                    s.phase,
                    Phase::InlineLexical | Phase::Bracket | Phase::Delimiter | Phase::PostText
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
                match TapeWalker::eval_tape_sidecar_at(
                    store,
                    table,
                    (p_start, rec_tape, rec_aux),
                    t_idx,
                    true,
                    Vec::new,
                ) {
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
            let exit_is_cont = table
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
                if let Some(&fst) = rec_aux.states.get(trec.link as usize) {
                    let fst_is_prose =
                        table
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
                            final_aux = Some(rec_aux);
                        }
                    }
                }
            }
        }
    }
    (final_state, final_aux, anc, attrs)
}

enum TailSidecarItem {
    Attrs(Option<String>, Attributes),
    Anchor(String),
}

fn extract_piece_tail_sidecars(
    store: &TextStore,
    table: &PhaseTable,
    (tp_start, tp_rec): (usize, &Arc<PieceRecord>),
    scope_d: usize,
    out: &mut Vec<TailSidecarItem>,
) -> bool {
    let mut tp_d = tp_rec.entry_state().container_depth();
    let mut tp_open = 0usize;
    let mut tp_idx = 0usize;
    let mut saw_prior_content = false;
    while let Some(tr) = tp_rec.tape.get(tp_idx) {
        if matches!(tr.tag, RecTag::ENTER | RecTag::EXIT) {
            let is_inl = table.spec_of(RuleId(tr.rule_or_depth)).is_some_and(|s| {
                matches!(
                    s.phase,
                    Phase::InlineLexical | Phase::Bracket | Phase::Delimiter | Phase::PostText
                ) && !matches!(
                    s.semantic.role,
                    ElemRole::BlockSidecar | ElemRole::InlineSidecar
                )
            });
            if is_inl {
                if out.is_empty() {
                    saw_prior_content = true;
                }
                tp_idx += 1;
                continue;
            }
        }
        if tr.tag == RecTag::ENTER {
            if tp_open == 0 && tp_d == scope_d {
                if let Some((isc, next_tp)) = TapeWalker::lower_inline_sidecar_at(
                    store,
                    table,
                    (tp_start, &tp_rec.tape, &tp_rec.aux),
                    tp_idx,
                ) {
                    if let Some(InlineNodeAction::InlineAttrs {
                        anchor: ca,
                        attrs: cat,
                    }) = isc.inline_action
                    {
                        out.push(TailSidecarItem::Attrs(ca, cat));
                    }
                    tp_idx = next_tp;
                    continue;
                }
                if let Some(&tr_st) = tp_rec.aux.states.get(tr.link as usize) {
                    let is_anc_line =
                        table
                            .spec_of(tr_st.rule)
                            .and_then(|s| s.block)
                            .is_some_and(|b| {
                                matches!((b.peer_kind)(tr_st), BlockPeerKind::AnchorLine { .. })
                            });
                    if is_anc_line {
                        if let Some(txt) = tp_rec.aux.texts.get(tr_st.aux as usize) {
                            if !txt.is_empty() {
                                out.push(TailSidecarItem::Anchor(txt.to_string()));
                            }
                        }
                    }
                }
            }
            if out.is_empty() {
                saw_prior_content = true;
            }
            if table
                .spec_of(RuleId(tr.rule_or_depth))
                .is_some_and(|s| s.phase == Phase::Container)
            {
                tp_d += 1;
            } else {
                tp_open += 1;
            }
        } else if tr.tag == RecTag::EXIT {
            if tp_open > 0 {
                tp_open -= 1;
            } else if table
                .spec_of(RuleId(tr.rule_or_depth))
                .is_some_and(|s| s.phase == Phase::Container)
            {
                tp_d = tp_d.saturating_sub(1);
            }
        } else if out.is_empty() && tr.tag != RecTag::SPACE {
            saw_prior_content = true;
        }
        tp_idx += 1;
    }
    saw_prior_content || out.is_empty()
}

#[allow(clippy::too_many_lines)]
fn build_shell_from_opener(
    tree: &TileTree,
    store: &TextStore,
    table: &PhaseTable,
    (op_start, op_rec): (usize, &Arc<PieceRecord>),
    (scope_d, fallback_st): (usize, ElemState),
    sc: &ScopeWindowInfo,
) -> Option<(NodeHead, Option<ElemState>)> {
    let (op_tape, op_aux) = if op_rec.cached_stats.has_host_sidecar {
        (&*op_rec.tape, &op_rec.aux)
    } else {
        (&*op_rec.skeleton.block_tape, &op_rec.skeleton.block_aux)
    };
    let found_enter = find_enter_state_at_depth(
        table,
        op_rec.entry_state().container_depth(),
        (op_tape, op_aux),
        scope_d,
        fallback_st.rule,
    );
    let base_st = found_enter.map_or(fallback_st, |(_, s)| s);
    let enter_start = found_enter.map_or(0, |(idx, _)| idx + 1);

    // Depth-accurate folded exit & sidecar resolution across `sc.end_piece - 1`.
    let (st, folded_aux_opt, _, _) = resolve_folded_sidecars_in_tree(
        tree,
        store,
        table,
        sc,
        scope_d,
        base_st,
        Some(&(0..tree.piece_count())),
    );
    let aux_ref = folded_aux_opt.unwrap_or(op_aux);

    let spec = table.spec_of(st.rule)?;
    let bhooks = spec.block?;
    let pk = (bhooks.peer_kind)(st);
    let is_sealed = match pk {
        BlockPeerKind::FencedBox { closed } | BlockPeerKind::RawLines { closed, .. } => {
            closed || sc.sealed
        }
        _ => true,
    };

    let op_bounds = Bounds::new(op_start, op_start + op_rec.piece_bytes());
    let mut delim_holes = HoleList::new();
    if bhooks.table_columns.is_some() && bhooks.shell_of.is_none() {
        for &h in &op_rec.skeleton.rel_holes {
            delim_holes.push_merged(Bounds::new(op_start + h.start, op_start + h.end));
        }
        let line1_end = store.next_line_end(sc.bounds.start).min(store.len_bytes());
        if line1_end >= op_bounds.end && line1_end < sc.bounds.end {
            if let Some((_, d_start, d_rec)) = tree.piece_at_byte(line1_end) {
                for &h in &d_rec.skeleton.rel_holes {
                    delim_holes.push_merged(Bounds::new(d_start + h.start, d_start + h.end));
                }
            }
        }
    }
    let view = shell_lower_view(
        store,
        table,
        aux_ref,
        (op_bounds, sc.bounds),
        &[],
        delim_holes.as_slice(),
    );
    let (mut kind, mut slot, mut closed_flag) = if let Some(sf) = bhooks.shell_of {
        sf(&view, st, is_sealed)
    } else {
        ((spec.semantic.lower)(&view, st, Vec::new()), 0, true)
    };

    let accepts_attrs = (bhooks.accepts_block_attrs)(st);
    let mut anc = accepts_attrs
        .then(|| resolve_anchor_in_tree(tree, table, sc))
        .flatten();
    let mut attrs = Attributes::default();

    let mut local_sub = 0usize;
    for (t_idx, trec) in op_tape.iter().enumerate().skip(enter_start) {
        if trec.tag == RecTag::EXIT {
            if local_sub == 0 {
                break;
            }
            local_sub -= 1;
            continue;
        }
        if trec.tag == RecTag::ENTER {
            if local_sub > 0 {
                local_sub += 1;
                continue;
            }
            local_sub += 1;
            let sidecar_opt = TapeWalker::eval_tape_sidecar_at(
                store,
                table,
                (op_start, op_tape, op_aux),
                t_idx,
                false,
                || {
                    if op_rec.exit_state().ends_line() {
                        return Vec::new();
                    }
                    let line1_end = store.next_line_end(op_start).min(store.len_bytes());
                    let hp = if line1_end > op_start {
                        tree.piece_at_byte(line1_end - 1)
                            .map_or(sc.start_piece, |(p, _, _)| p.min(sc.end_piece - 1))
                    } else {
                        sc.start_piece
                    };
                    let mut cand_hps = Vec::new();
                    tree.collect_line_tail_sidecar_pieces(
                        table,
                        sc.start_piece,
                        hp,
                        false,
                        &mut cand_hps,
                    );
                    let mut rev_nested = Vec::new();
                    for cur_hp in cand_hps {
                        let Some((cl_start, cl_rec)) = tree.piece_at(cur_hp) else {
                            break;
                        };
                        let mut piece_nested = Vec::new();
                        let mut cl_idx = 0usize;
                        let mut cl_d = 0usize;
                        let mut saw_prior_content = false;
                        while let Some(cr) = cl_rec.tape.get(cl_idx) {
                            if cr.tag == RecTag::ENTER {
                                if cl_d == 0 {
                                    if let Some((built_isc, next_cl)) =
                                        TapeWalker::lower_inline_sidecar_at(
                                            store,
                                            table,
                                            (cl_start, &cl_rec.tape, &cl_rec.aux),
                                            cl_idx,
                                        )
                                    {
                                        piece_nested.push(built_isc);
                                        cl_idx = next_cl;
                                        continue;
                                    }
                                }
                                if piece_nested.is_empty() {
                                    saw_prior_content = true;
                                }
                                cl_d += 1;
                            } else if cr.tag == RecTag::EXIT {
                                if cl_d == 0 {
                                    break;
                                }
                                cl_d -= 1;
                            } else if piece_nested.is_empty() && cr.tag != RecTag::SPACE {
                                saw_prior_content = true;
                            }
                            cl_idx += 1;
                        }
                        let stop = saw_prior_content || piece_nested.is_empty();
                        rev_nested.push(piece_nested);
                        if stop {
                            break;
                        }
                    }
                    let mut extra = Vec::new();
                    for piece_nested in rev_nested.into_iter().rev() {
                        extra.extend(piece_nested);
                    }
                    extra
                },
            );
            match sidecar_opt {
                Some(BlockSidecar::ContainerHeader {
                    variant,
                    collapsed,
                    anchor: ca,
                    attrs: cat,
                    ..
                }) => {
                    if let Kind::Callout {
                        variant: ref mut vd,
                        collapsed: ref mut cd,
                        ..
                    } = kind
                    {
                        *vd = variant;
                        *cd = collapsed;
                        if vd.is_some() {
                            slot = 1;
                        }
                    }
                    if ca.is_some() {
                        anc = ca;
                    }
                    attrs.classes.extend(cat.classes);
                    attrs.records.extend(cat.records);
                }
                Some(BlockSidecar::Attrs {
                    anchor: ca,
                    attrs: cat,
                }) => {
                    if ca.is_some() {
                        anc = ca;
                    }
                    attrs.classes.extend(cat.classes);
                    attrs.records.extend(cat.records);
                }
                _ => {}
            }
        }
    }

    if accepts_attrs && spec.phase != Phase::Container && sc.end_piece > sc.start_piece + 1 {
        let mut tail_hi = sc.end_piece - 1;
        if sc.anchored && tail_hi > sc.start_piece {
            let is_alone_anc = tree.piece_item(tail_hi).is_some_and(|r| {
                matches!(r.skeleton.scope.first, LeftBorder::Anchor { .. })
                    && r.skeleton.scope.blocks == 1
            });
            if is_alone_anc {
                tail_hi -= 1;
            }
        }
        if tail_hi > sc.start_piece {
            let mut line_tails = [0usize; 2];
            let mut tail_count = 0usize;
            if let Some((th_start, th_rec)) = tree.piece_at(tail_hi) {
                let has_folded_exit = !th_rec.skeleton.block_aux.states.is_empty()
                    && th_rec
                        .skeleton
                        .block_tape
                        .iter()
                        .any(|tr| tr.tag == RecTag::EXIT && (tr.flag & EXIT_FOLDED) != 0);
                if has_folded_exit {
                    let ul_line_s = store.line_start_from(th_start);
                    if ul_line_s > sc.bounds.start {
                        if let Some((prev_p, _, _)) = tree.piece_at_byte(ul_line_s - 1) {
                            if prev_p > sc.start_piece && prev_p < tail_hi {
                                line_tails[tail_count] = prev_p;
                                tail_count += 1;
                            }
                        }
                    }
                }
                line_tails[tail_count] = tail_hi;
                tail_count += 1;
            }
            for &line_tail in &line_tails[..tail_count] {
                let mut cand_tps = Vec::new();
                tree.collect_line_tail_sidecar_pieces(
                    table,
                    sc.start_piece,
                    line_tail,
                    true,
                    &mut cand_tps,
                );
                let mut rev_items: Vec<Vec<TailSidecarItem>> = Vec::new();
                for cur_tp in cand_tps {
                    let Some((tp_start, tp_rec)) = tree.piece_at(cur_tp) else {
                        break;
                    };
                    let mut piece_items = Vec::new();
                    let stop = extract_piece_tail_sidecars(
                        store,
                        table,
                        (tp_start, tp_rec),
                        scope_d,
                        &mut piece_items,
                    );
                    rev_items.push(piece_items);
                    if stop {
                        break;
                    }
                }
                for piece_items in rev_items.into_iter().rev() {
                    for it in piece_items {
                        match it {
                            TailSidecarItem::Attrs(ca, cat) => {
                                if ca.is_some() && anc.is_none() {
                                    anc = ca;
                                }
                                attrs.classes.extend(cat.classes);
                                attrs.records.extend(cat.records);
                            }
                            TailSidecarItem::Anchor(txt) => {
                                if anc.is_none() {
                                    anc = Some(txt);
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    if accepts_attrs
        && anc.is_none()
        && matches!((bhooks.peer_kind)(st), BlockPeerKind::ListItem { .. })
    {
        anc = resolve_list_item_first_line_anchor(tree, store, table, sc, scope_d);
    }

    if let Kind::CodeBlock {
        fenced: true,
        ref mut closed,
        ..
    } = kind
    {
        *closed = is_sealed;
        closed_flag = is_sealed;
    }

    let table_state = bhooks.table_columns.map(|_| st);

    let mut shell = Node::new(kind, Bounds::new(0, 0));
    if accepts_attrs {
        attach_attrs_to_node(&mut shell, anc, attrs);
    }
    Some((
        NodeHead {
            shell,
            slot,
            closed: closed_flag,
            opener: None,
        },
        table_state,
    ))
}

fn resolve_list_item_first_line_anchor(
    tree: &TileTree,
    store: &TextStore,
    table: &PhaseTable,
    sc: &ScopeWindowInfo,
    item_depth: usize,
) -> Option<String> {
    let doc_len = store.len_bytes();
    let open_line_end = store.next_line_end(sc.bounds.start).min(doc_len);
    let inner_d = item_depth + 1;
    let mut in_first_prose = false;
    let mut saw_first_block = false;

    let line0_last_excl = if open_line_end > sc.bounds.start {
        tree.piece_at_byte(open_line_end - 1)
            .map_or(sc.start_piece + 1, |(p, _, _)| (p + 1).min(sc.end_piece))
    } else {
        (sc.start_piece + 1).min(sc.end_piece)
    };
    let mut cand_pieces = vec![sc.start_piece];
    if line0_last_excl > sc.start_piece + 1 {
        tree.collect_aux_state_pieces((sc.start_piece + 1)..line0_last_excl, &mut cand_pieces);
    }

    for p_idx in cand_pieces {
        let (p_start, rec) = tree.piece_at(p_idx)?;
        if p_start >= open_line_end {
            break;
        }
        let mut cur_d = rec.entry_state().container_depth();
        let mut local_non_cont = usize::from(in_first_prose);
        for trec in &rec.skeleton.block_tape {
            if matches!(trec.tag, RecTag::ENTER | RecTag::EXIT) {
                let is_inline_span = table.spec_of(RuleId(trec.rule_or_depth)).is_some_and(|s| {
                    matches!(
                        s.phase,
                        Phase::InlineLexical | Phase::Bracket | Phase::Delimiter | Phase::PostText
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
                let abs_start = p_start + (trec.rel_start as usize);
                let st = rec
                    .skeleton
                    .block_aux
                    .states
                    .get(trec.link as usize)
                    .copied()
                    .unwrap_or(ElemState {
                        rule: RuleId(trec.rule_or_depth),
                        ..ElemState::default()
                    });
                let sp_opt = table.spec_of(st.rule);
                let b_opt = sp_opt.and_then(|s| s.block);
                let is_cont = sp_opt.is_some_and(|s| s.phase == Phase::Container);
                let pk = b_opt.map(|b| (b.peer_kind)(st));
                if cur_d == inner_d {
                    if local_non_cont == 0 {
                        let is_non_block =
                            matches!(pk, Some(BlockPeerKind::Vacant | BlockPeerKind::Header))
                                || (sp_opt.is_some_and(|s| {
                                    matches!(
                                        s.semantic.role,
                                        ElemRole::BlockSidecar | ElemRole::InlineSidecar
                                    )
                                }) && !matches!(pk, Some(BlockPeerKind::AnchorLine { .. })));
                        if !is_non_block {
                            if matches!(pk, Some(BlockPeerKind::AnchorLine { .. })) {
                                if !saw_first_block {
                                    let tok_start = abs_start + (st.word_a as usize);
                                    if tok_start < open_line_end {
                                        return rec
                                            .skeleton
                                            .block_aux
                                            .texts
                                            .get(st.aux as usize)
                                            .filter(|txt| !txt.is_empty())
                                            .map(std::string::ToString::to_string);
                                    }
                                }
                                return None;
                            }
                            if !saw_first_block && !is_cont && table.is_prose_fallback(st.rule) {
                                saw_first_block = true;
                                in_first_prose = true;
                            } else {
                                return None;
                            }
                        }
                    } else if local_non_cont == 1
                        && in_first_prose
                        && matches!(pk, Some(BlockPeerKind::AnchorLine { .. }))
                    {
                        let tok_start = abs_start + (st.word_a as usize);
                        if tok_start < open_line_end {
                            return rec
                                .skeleton
                                .block_aux
                                .texts
                                .get(st.aux as usize)
                                .filter(|txt| !txt.is_empty())
                                .map(std::string::ToString::to_string);
                        }
                        return None;
                    }
                }
                if is_cont {
                    cur_d += 1;
                } else {
                    local_non_cont += 1;
                }
            } else if trec.tag == RecTag::EXIT {
                let r_id = RuleId(trec.rule_or_depth);
                let is_cont = table
                    .spec_of(r_id)
                    .is_some_and(|s| s.phase == Phase::Container);
                if !is_cont && local_non_cont > 0 {
                    local_non_cont -= 1;
                    if local_non_cont == 0 && in_first_prose {
                        return None;
                    }
                } else if is_cont {
                    cur_d = cur_d.saturating_sub(1);
                    if cur_d < inner_d && saw_first_block {
                        return None;
                    }
                }
            }
        }
        if rec.exit_state().ends_line() {
            break;
        }
    }
    None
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
