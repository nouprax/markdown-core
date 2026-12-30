//! Read-only projections from one [`Snapshot`][crate::session::Snapshot]: AST, tokens,
//! per-tile/sub-part nodes, delimiter partners, table cell columns, and unresolved references (`L5`).
//!
//! Nothing here is stored or cached. Every function is a pure projection over
//! `PartView` (`L4`-base) and `RelationIndex`, leaving all transaction counters
//! untouched and never importing `session::driver` or touching raw tape records.

use super::part::{narrow_wide, PartView};
pub use super::part::{
    Class, LeafPiece, Mark, MarkRole, MarkState, Partner, TileNodes, Token, TokenOwner,
};
pub(crate) use super::part::{PartSlice, Plan};
use crate::ast::{Bounds, Flow, Node};
use crate::kernel::inline::{BareMark, BareSpan};
use crate::kernel::table::PhaseTable;
use crate::session::index::RelationIndex;
use crate::session::scope::Bares;
use crate::session::tree::TileTree;
use crate::session::UnresolvedReference;
pub use crate::text::SourceText;
use crate::text::TextStore;
use core::ops::Range;
use std::collections::BTreeMap;

/// Read-only projection handle over a committed snapshot (`L5`).
#[derive(Clone, Copy)]
pub(crate) struct Reader<'a> {
    part: PartView<'a>,
    relations: &'a RelationIndex,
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
            part: PartView::new(tree, text, table, doc_span_end),
            relations,
        }
    }

    #[must_use]
    pub(crate) fn materialize_ast(&self) -> Node {
        self.part.materialize_ast()
    }

    #[must_use]
    pub(crate) fn pieces(&self, tile: usize) -> Option<Range<usize>> {
        self.part.pieces(tile)
    }

    #[must_use]
    pub(crate) fn part_in(&self, tile: usize, bounds: Bounds) -> Option<PartSlice> {
        self.part.part_in(tile, bounds)
    }

    #[must_use]
    pub(crate) fn part_bounds_in(&self, tile: usize, bounds: Bounds) -> Option<Bounds> {
        self.part.part_bounds_in(tile, bounds)
    }

    #[must_use]
    pub(crate) fn container(&self, tile: usize, depth: usize) -> Option<Bounds> {
        self.part.container(tile, depth)
    }

    pub(crate) fn plan_part(&self, part: PartSlice, omit_text_data: bool) -> Option<Plan> {
        self.part.plan_part(part, omit_text_data)
    }

    pub(crate) fn read(&self, pieces: Range<usize>) -> Option<(Plan, Vec<Token>)> {
        self.part.read(pieces)
    }

    pub(crate) fn tokens_in_part(&self, part: &PartSlice) -> Option<Vec<Token>> {
        self.part.tokens_in_part(part)
    }

    pub(crate) fn cell_column_at(&self, tile: usize, byte: usize) -> Option<u32> {
        self.part.cell_column_at(tile, byte)
    }

    pub(crate) fn table_columns(&self, tile: usize) -> Option<Vec<Flow>> {
        self.part.table_columns(tile)
    }

    pub(crate) fn part_table_columns(
        &self,
        tile: usize,
        bounds: Bounds,
    ) -> Option<(u32, Vec<Flow>)> {
        self.part.part_table_columns(tile, bounds)
    }

    /// Resolves the partner `(tile_index, token_index)` of `token` in `tile` in `O(log B + piece)`.
    pub(crate) fn partner_of(&self, tile: usize, token: u32) -> Option<(usize, u32)> {
        let tree = self.part.tree;
        let tile_pieces = self.pieces(tile)?;
        let (piece_idx, start_ord) =
            tree.piece_of_token_in_tile(tile_pieces.clone(), token as usize)?;
        let local_at = (token as usize).checked_sub(start_ord)?;
        let (plan_opt, list) = if let Some(fast) = self.part.piece_fast_tokens(piece_idx) {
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
                let (far_piece, _, _) = tree.piece_at_byte(aim_byte)?;
                let far_tile = tree.tile_of(far_piece)?;
                let far_tile_pieces = self.pieces(far_tile)?;
                let far_base = tree.tokens_before_in_tile(far_tile_pieces, far_piece);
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
                let (p_start, rec) = tree.piece_at(piece_idx)?;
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
                    let (far_p_start, far_rec) = tree.piece_at(far_piece)?;
                    let far_base = tree.tokens_before_in_tile(tile_pieces, far_piece);
                    let far_list = match self.part.piece_fast_tokens(far_piece) {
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
                    let (far_piece, far_p_start, far_rec) = tree.piece_at_order_key(far_order)?;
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
                    let far_base = tree.tokens_before_in_tile(tile_pieces, far_piece);
                    let far_list = match self.part.piece_fast_tokens(far_piece) {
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
        let tree = self.part.tree;
        let tile_pieces = self.pieces(tile)?;
        let (piece_idx, _, _) = tree.piece_at_byte(offset)?;
        if !tile_pieces.contains(&piece_idx) {
            return None;
        }
        let list = match self.part.piece_fast_tokens(piece_idx) {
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
        let start_ord = tree.tokens_before_in_tile(tile_pieces, piece_idx);
        let (far_tile, far_tok_ord) = self.partner_of(tile, narrow_wide(start_ord + local_at))?;
        let far_tile_pieces = self.pieces(far_tile)?;
        let (far_piece, far_start_ord) =
            tree.piece_of_token_in_tile(far_tile_pieces, far_tok_ord as usize)?;
        let (_, far_list) = self.read(far_piece..far_piece + 1)?;
        Some((
            far_tile,
            far_list
                .get((far_tok_ord as usize) - far_start_ord)?
                .clone(),
        ))
    }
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
        let tree = self.part.tree;
        let table = self.part.table;
        let mut out = Vec::new();
        for piece in tree.bare_pieces(table, pieces) {
            let (base, rec) = tree.piece_at(piece)?;
            let base_cells = tree.cells_before(piece);

            for (hi, host) in rec.hosts.iter().enumerate() {
                if !rec.host_is_live(table, base_cells, hi) || host.cache.bares.is_empty() {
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
        let tree = self.part.tree;
        let pieces = self.pieces(tile)?;
        let (from, _) = tree.piece_at(pieces.start)?;
        let (end, rec) = tree.piece_at(pieces.end - 1)?;
        self.unresolved_at(tile, Bounds::new(from, end + rec.piece_bytes()))
    }

    pub(crate) fn unresolved_around(&self, tile: usize) -> Option<Run> {
        let tree = self.part.tree;
        let pieces = self.pieces(tile)?;
        let mut tiles = tile..tile + 1;
        let pieces = self.balanced(pieces, false, |piece| {
            let other = tree.tile_of(piece)?;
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
        let tree = self.part.tree;
        let pieces = self.part.pieces_in(tile, part)?;
        let tile_pieces = self.pieces(tile)?;
        if !tree.all_bares().abut {
            return Some(Vec::new());
        }
        let pieces = self.balanced(pieces, true, |piece| Some(piece..piece + 1))?;
        let (from, _) = tree.piece_at(tile_pieces.start)?;
        let (last, rec) = tree.piece_at(tile_pieces.end - 1)?;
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
        let tree = self.part.tree;
        loop {
            let sum: Bares = tree.sum_as(pieces.clone());
            if sum.unresolved == 0 && !beside {
                return Some(pieces);
            }
            let piece = if sum.balance.closes > 0 {
                tree.bare_back(pieces.start, sum.balance.closes)
            } else if sum.balance.opens > 0 {
                tree.bare_ahead(pieces.end, sum.balance.opens)
            } else if beside {
                self.beside(&pieces)
                    .or_else(|| tree.bare_back(pieces.start, 1))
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
        let tree = self.part.tree;
        let (from, _) = tree.piece_at(pieces.start)?;
        let (last, rec) = tree.piece_at(pieces.end - 1)?;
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
            (tree.piece_at(after).is_some()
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
        let tree = self.part.tree;
        let sum = tree.sum_as::<Bares>(pieces.clone());
        if sum.unresolved < 4 || !sum.abut {
            return Some(Vec::new());
        }
        let (last, rec) = tree.piece_at(pieces.end - 1)?;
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
        let tree = self.part.tree;
        let text = self.part.text;
        let hooks = self.part.table.unresolved_ref_hooks()?;
        if until == Some(from) {
            return Some(String::new());
        }
        let (piece, mut base, _) = tree.piece_at_byte(anchor)?;
        let mut rec_iter = tree.records(piece);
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
                    let mut chunks = text.raw_chunks(pos, part_e);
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
        let Some(hooks) = self.part.table.unresolved_ref_hooks() else {
            return false;
        };
        self.part.text.byte_at(open) == Some(hooks.open_code)
            && self
                .read_label(open, open + 1, None, true)
                .and_then(|text| (hooks.format_ref_label)(&text, true, false))
                .is_some()
    }

    fn senses(&self, pairs: &[BarePair]) -> Vec<Option<Sense>> {
        let Some(hooks) = self.part.table.unresolved_ref_hooks() else {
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
