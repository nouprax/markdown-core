//! Versioned document editing session, immutable snapshots, coordinate mapping,
//! incremental diff notifications, and locality metrics.

pub mod driver;
pub mod index;
pub(crate) mod part;
pub mod profile;
pub mod read;
pub mod scope;
pub mod tree;

use crate::ast::{Bounds, Flow, Node};
pub use crate::contract::{HostId, OwnerId, Revision, SessionError};
use crate::text;
pub use crate::text::{
    CommittedEdit, Edit, Position, Scope, Side, SourceText, TextChunks, TextEdit, Unit,
};
pub use crate::util::classes::normalize_label;
use driver::{
    commit_transaction, open_forced_cuts, open_initial, CommitInput, DriverState, FaultSwitch,
    IdSource, Outcome,
};
pub use profile::{
    Base, CustomInlineFn, CustomInlineMatch, DialectProfile, Feature, FeatureSet, Phase,
    ProfileBuilder, ProfileChoice, ProfileError, ProfileId, RuleId, RuleSpec,
};
pub use read::{
    Class, LeafPiece, Mark, MarkRole, MarkState, Partner, TileNodes, Token, TokenOwner,
};
pub use scope::{ContainerOpener, NodeHead, ShellField, ShellFields};
use std::sync::Arc;

/// Explicit reason why a parse fell back to a whole-document pass.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FallbackReason {
    /// Active [`DialectProfile`] changed between revisions.
    ProfileSwitch,
}

/// Real per-transaction work counters for locality verification (Spec §7.2.C & D).
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Counters {
    pub scanned_bytes: usize,
    pub failed_probe_bytes: usize,
    pub block_lines: usize,
    pub inline_hosts: usize,
    pub inline_bytes: usize,
    pub ref_lookups: usize,
    pub semantic_key_count: usize,
    pub remote_hosts: usize,
    pub created_blocks: usize,
    pub reused_blocks: usize,
    pub created_inlines: usize,
    pub reused_inlines: usize,
    pub index_updates: usize,
    pub tree_steps: usize,
    pub materialized_nodes: usize,
    pub full_fallbacks: usize,
    pub fallback_reasons: Vec<FallbackReason>,
    pub ran_to_eof: bool,
    pub flattened_bytes: usize,
}

/// Why a tile is in an [`EditDiff`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u8)]
pub enum Cause {
    /// Source bytes inside the tile changed.
    Text = 1,
    /// What the tile itself contributes changed: its nodes, its piece of a
    /// leaf, a container opener, or its tokens, past the shift of the edits.
    Structure = 2,
    /// A definition that one of its hosts probed came, went, or names
    /// another target.
    Reference = 4,
}

/// A set of [`Cause`]s.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Causes(u8);

impl Causes {
    /// The set with `cause` too.
    #[must_use]
    pub fn with(self, cause: Cause) -> Self {
        Self(self.0 | cause as u8)
    }

    /// Whether `cause` is in the set.
    pub fn has(self, cause: Cause) -> bool {
        self.0 & cause as u8 != 0
    }

    /// Whether the set has no cause.
    pub fn is_vacant(self) -> bool {
        self.0 == 0
    }

    /// The set as bits: the sum of its causes.
    pub fn bits(self) -> u8 {
        self.0
    }
}

/// One changed tile of an [`EditDiff`].
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TileDelta {
    pub owner: OwnerId,
    /// Where the tile was; `None` for an inserted tile.
    pub before: Option<Bounds>,
    /// Where the tile is; `None` for a removed tile.
    pub after: Option<Bounds>,
    /// Disjoint sub-parts of `after` that read otherwise: each part of the
    /// tile outside them reads as it did, moved (its bytes, tokens, path and
    /// nodes). Empty when `after` is `None`; non-empty disjoint bounds inside
    /// `after` when `after` is `Some(_)`, each readable alone through
    /// [`Snapshot::tile_nodes_in`] and [`Snapshot::tile_tokens_in`].
    pub touched_parts: Box<[Bounds]>,
    pub causes: Causes,
}

/// Metadata change on a surviving enclosing container in an [`EditDiff`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ContainerDelta {
    /// Owner of the tile where this container opens.
    pub opener_owner: OwnerId,
    /// Full span of the container in the new snapshot.
    pub bounds: Bounds,
    /// Zero-based container depth from the document root.
    pub depth: u16,
    /// Which [`ShellField`] metadata values changed on the container shell.
    pub altered_fields: ShellFields,
}

/// Incremental notification emitted alongside a new [`Snapshot`].
///
/// A tile that is not in `tiles` is as it was, moved by `text_edits`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct EditDiff {
    pub base_revision: Revision,
    pub new_revision: Revision,
    pub text_edits: Vec<CommittedEdit>,
    /// The changed tiles, in the order of where each is, then was.
    pub tiles: Vec<TileDelta>,
    /// Surviving enclosing containers whose shell metadata changed, ordered by
    /// `(bounds.start, depth)`.
    pub containers: Vec<ContainerDelta>,
}

impl EditDiff {
    /// Empty diff returned for no-op edit batches.
    pub fn vacant(revision: Revision) -> Self {
        Self {
            base_revision: revision,
            new_revision: revision,
            text_edits: Vec::new(),
            tiles: Vec::new(),
            containers: Vec::new(),
        }
    }

    /// True when neither text nor syntax changed.
    pub fn is_vacant(&self) -> bool {
        self.text_edits.is_empty() && self.tiles.is_empty() && self.containers.is_empty()
    }
}

/// Resolved link reference winner metadata.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ResolvedRef {
    pub owner: OwnerId,
    pub label: String,
    pub destination: String,
    pub title: Option<String>,
}

/// A full or collapsed reference that no definition resolves
/// ([`Snapshot::unresolved_in`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UnresolvedReference {
    /// The reference, from its first `[` to its last `]`, in absolute
    /// UTF-8 bytes.
    pub whole: Bounds,
    /// Its label, between the brackets, in absolute UTF-8 bytes: on
    /// lines in containers, that holds their prefixes too.
    pub label: Bounds,
    /// The label as a definition names it ([`normalize_label`] of its
    /// text with no container prefix), as the parser looks it up.
    pub key: String,
}

/// Immutable, `Send + Sync` document revision snapshot.
#[derive(Clone, Debug)]
pub struct Snapshot {
    revision: Revision,
    profile: Arc<DialectProfile>,
    state: Arc<DriverState>,
    counters: Counters,
}

impl Snapshot {
    /// Revision number of this snapshot.
    pub fn revision(&self) -> Revision {
        self.revision
    }

    /// Compiled dialect profile of this snapshot.
    pub fn profile(&self) -> &DialectProfile {
        &self.profile
    }

    /// Work counters recorded by the transaction that produced this snapshot.
    pub fn counters(&self) -> &Counters {
        &self.counters
    }

    /// Total UTF-8 byte length of this snapshot's text (`O(1)`).
    pub fn len_bytes(&self) -> usize {
        self.state.text.len_bytes()
    }

    /// Borrowed text of this snapshot with every unit conversion (`O(1)`).
    pub fn source_text(&self) -> SourceText<'_> {
        SourceText::new(&self.state.text)
    }

    fn reader(&self) -> read::Reader<'_> {
        read::Reader::new(
            &self.state.tree,
            &self.state.text,
            &self.state.relations,
            self.profile.phase_table(),
            self.state.doc_span_end,
        )
    }

    /// The index of the tile of `owner`, in `O(log B)`.
    pub fn tile_index_of(&self, owner: OwnerId) -> Option<usize> {
        let &order = self.state.relations.owner_order(owner)?;
        let tree = &self.state.tree;
        let (piece, _, rec) = tree.piece_at_order_key(order)?;
        let tile = tree.tile_of(piece)?;
        // A tile is of the owner of its first piece.
        (rec.owner_id == owner && tree.tile_pieces(tile)?.start == piece).then_some(tile)
    }

    /// The tile that holds byte `offset`, in `O(log B)`: the last tile for
    /// the end of the document, none past it or in a document with no
    /// bytes.
    pub fn tile_at_byte(&self, offset: usize) -> Option<usize> {
        if offset > self.len_bytes() {
            return None;
        }
        let (piece, _, _) = self.state.tree.piece_at_byte(offset)?;
        let last = self.tile_count().checked_sub(1)?;
        Some(
            self.state
                .tree
                .tile_of(piece)
                .map_or(last, |tile| tile.min(last)),
        )
    }

    /// What tile `tile` adds to the document: its complete nodes, and the
    /// containers around them that reach past it. `O(log B + tile)` for a
    /// tile outside definition lists.
    pub fn tile_nodes(&self, tile: usize) -> Option<TileNodes> {
        self.tile_nodes_in(tile, self.tile_bounds_at(tile)?)
    }

    /// The tokens of tile `tile`, which partition it, in source order.
    /// `O(log B + tile)`, like [`Snapshot::tile_nodes`].
    pub fn tile_tokens(&self, tile: usize) -> Option<Vec<Token>> {
        self.tile_tokens_in(tile, self.tile_bounds_at(tile)?)
    }

    /// What tile `tile` adds to the document around `bounds`, which are in
    /// it: [`TileNodes::bounds`] are the part of the tile that was read,
    /// which holds `bounds` and is the whole tile or a part of a long line
    /// of it. A block that the part cuts (a paragraph, a heading, a row of
    /// a table) is the last container of the path, and text that goes on
    /// past the part ends with it. None for bounds that are not in the
    /// tile. `O(log B + part)`.
    pub fn tile_nodes_in(&self, tile: usize, bounds: Bounds) -> Option<TileNodes> {
        let reader = self.reader();
        reader
            .plan_part(reader.part_in(tile, bounds)?, false)
            .map(read::Plan::into_nodes)
    }

    /// Structural skeleton of [`Snapshot::tile_nodes_in`] with text literals omitted (`O(log B + part)`).
    #[doc(hidden)]
    pub fn tile_skeleton_in(&self, tile: usize, bounds: Bounds) -> Option<TileNodes> {
        let reader = self.reader();
        reader
            .plan_part(reader.part_in(tile, bounds)?, true)
            .map(read::Plan::into_nodes)
    }

    /// The tokens of the part of tile `tile` that
    /// [`Snapshot::tile_nodes_in`] reads for `bounds`, which partition that
    /// part, in source order: those of the tile, each as much of it as is
    /// in the part. `O(log B + part)`.
    pub fn tile_tokens_in(&self, tile: usize, bounds: Bounds) -> Option<Vec<Token>> {
        let reader = self.reader();
        reader.tokens_in_part(&reader.part_in(tile, bounds)?)
    }

    /// The [`Bounds`] of the part of `tile` that [`Snapshot::tile_nodes_in`]
    /// and [`Snapshot::tile_tokens_in`] read for `bounds`, resolved in `O(log B)`.
    pub fn tile_part_bounds(&self, tile: usize, bounds: Bounds) -> Option<Bounds> {
        self.reader().part_bounds_in(tile, bounds)
    }

    /// Zero-based table column index of the cell containing `offset` inside
    /// `tile`, resolved in `O(log B + piece)`.
    pub fn cell_column_at(&self, tile: usize, offset: usize) -> Option<u32> {
        self.reader().cell_column_at(tile, offset)
    }

    /// Full column alignment vector of the enclosing table when `tile` belongs
    /// to a table, resolved in `O(log B + cols)`.
    pub fn table_columns(&self, tile: usize) -> Option<Vec<Flow>> {
        self.reader().table_columns(tile)
    }

    /// Starting column index and column alignment vector for the part of a
    /// table row read around `bounds` in `tile`, resolved in `O(log B + part)`.
    pub fn part_table_columns(&self, tile: usize, bounds: Bounds) -> Option<(u32, Vec<Flow>)> {
        self.reader().part_table_columns(tile, bounds)
    }

    /// The delimiter that token `token` of tile `tile` pairs with, as a
    /// tile and an index among that tile's tokens.
    pub fn partner_of(&self, tile: usize, token: u32) -> Option<(usize, u32)> {
        self.reader().partner_of(tile, token)
    }

    /// The token at `offset` of tile `tile`, preferring the one that
    /// starts there, and the delimiter that it pairs with: its tile and
    /// the token itself. Only the piece that holds each is read, where
    /// [`Snapshot::partner_of`] takes the index of the token among those of
    /// the whole tile. `O(log B + part)`.
    pub fn partner_at(&self, tile: usize, offset: usize) -> Option<(usize, Token)> {
        self.reader().partner_at(tile, offset)
    }

    /// The full and collapsed references (`[text][label]`, `[label][]`,
    /// and those of images) that no definition resolves and that have
    /// bytes in tile `tile`, in source order: each whole, its label, in
    /// absolute UTF-8 bytes, and the label as a definition names it. Each is two pairs of brackets that the parser
    /// read as `Unresolved`, side by side, that a definition of the label
    /// would make a link or an image of; the parser recorded what tells
    /// so, and no text is parsed again. `O(log B + pieces)` for a tile
    /// with no such bracket; one whose brackets span lines reads the tiles
    /// that they span.
    pub fn unresolved_in(&self, tile: usize) -> Vec<UnresolvedReference> {
        self.reader().unresolved_in(tile).unwrap_or_default()
    }

    /// The unresolved references of tile `tile` ([`Snapshot::unresolved_in`])
    /// that meet `part`, in absolute UTF-8 bytes in the tile: only the
    /// pieces that hold the part are read, with those that the brackets
    /// around it span. `O(log B + part)` where those are near, as the
    /// readers of a part of a long line are ([`Snapshot::tile_nodes_in`]).
    pub fn unresolved_at(&self, tile: usize, part: Bounds) -> Vec<UnresolvedReference> {
        self.reader().unresolved_at(tile, part).unwrap_or_default()
    }

    /// The tiles that the brackets of tile `tile` span, and every
    /// unresolved reference of those tiles ([`Snapshot::unresolved_in`]),
    /// in source order. Each bracket of those tiles pairs among them, so
    /// that no reference of a tile among them is past them: a pass over
    /// the tiles of the document asks one tile of each run and goes on
    /// after the run, reading each bracket once.
    pub fn unresolved_around(
        &self,
        tile: usize,
    ) -> (core::ops::Range<usize>, Vec<UnresolvedReference>) {
        self.reader()
            .unresolved_around(tile)
            .unwrap_or((tile..tile + 1, vec![]))
    }

    /// The whole of the container at index `depth` of
    /// [`TileNodes::path`] of tile `tile`, in absolute UTF-8 bytes.
    pub fn container_bounds(&self, tile: usize, depth: u16) -> Option<Bounds> {
        self.reader().container(tile, usize::from(depth))
    }

    /// Count of text leaves, and of those shared (pointer-identical) with `other`. Explicit `O(n)`.
    #[doc(hidden)]
    pub fn shared_text_leaves(&self, other: &Self) -> (usize, usize) {
        self.state.text.shared_leaves(&other.state.text)
    }

    /// Read a UTF-8 slice `[bounds.start, bounds.end)` without flattening the whole document.
    pub fn slice(&self, bounds: Bounds) -> String {
        self.state.text.slice_str(bounds)
    }

    /// Full text of this snapshot (explicit `O(n)` export).
    pub fn text(&self) -> String {
        self.state.text.full_text()
    }

    /// Ordered syntax tile owner IDs in this snapshot.
    pub fn block_owners(&self) -> Vec<OwnerId> {
        (0..self.tile_count())
            .filter_map(|tile| self.tile_owner_at(tile))
            .collect()
    }

    /// Total count of fine-grained syntax tiles (top-level and container-interior) in `O(1)`.
    pub fn tile_count(&self) -> usize {
        self.state.tree.tile_count()
    }

    /// How many pieces the tiles are kept as: a long line is kept in more
    /// than one, and each is read again by its own.
    #[doc(hidden)]
    pub fn piece_count(&self) -> usize {
        self.state.tree.piece_count()
    }

    /// Where piece `piece` is, in absolute UTF-8 bytes.
    #[doc(hidden)]
    pub fn piece_bounds_at(&self, piece: usize) -> Option<Bounds> {
        let (start, rec) = self.state.tree.piece_at(piece)?;
        Some(Bounds::new(start, start + rec.piece_bytes()))
    }

    /// Absolute UTF-8 byte [`Bounds`] of syntax tile `tile_index`, computed in `O(log B)`.
    pub fn tile_bounds_at(&self, tile_index: usize) -> Option<Bounds> {
        let tree = &self.state.tree;
        let pieces = tree.tile_pieces(tile_index)?;
        let (start, _) = tree.piece_at(pieces.start)?;
        let (last, rec) = tree.piece_at(pieces.end - 1)?;
        Some(Bounds::new(start, last + rec.piece_bytes()))
    }

    /// Owner of syntax tile `tile_index`, in `O(log B)`: the inverse of
    /// [`Snapshot::tile_index_of`].
    pub fn tile_owner_at(&self, tile_index: usize) -> Option<OwnerId> {
        let first = self.state.tree.tile_pieces(tile_index)?.start;
        let (_, rec) = self.state.tree.piece_at(first)?;
        Some(rec.owner_id)
    }

    /// Shared allocation address of syntax tile `tile_index` in `O(log B)`.
    pub fn shared_tile_addr(&self, tile_index: usize) -> Option<usize> {
        let first = self.state.tree.tile_pieces(tile_index)?.start;
        let (_, rec) = self.state.tree.piece_at(first)?;
        Some(Arc::as_ptr(rec) as usize)
    }

    /// Shared allocation address of the first inline artifact of syntax tile `tile_index` in `O(log B)`.
    pub fn shared_tile_inline_addr(&self, tile_index: usize) -> Option<usize> {
        let first = self.state.tree.tile_pieces(tile_index)?.start;
        let (_, rec) = self.state.tree.piece_at(first)?;
        rec.hosts.first().map(|h| Arc::as_ptr(&h.cache) as usize)
    }

    /// Total count of top-level AST blocks in `O(1)`.
    pub fn block_count(&self) -> usize {
        self.state.tree.ast_block_count(self.profile.phase_table())
    }

    /// Absolute UTF-8 byte [`Bounds`] of top-level AST block at `index`, computed in `O(log^2 B)`.
    pub fn block_bounds_at(&self, index: usize) -> Option<Bounds> {
        self.state
            .tree
            .ast_block_bounds(self.profile.phase_table(), self.state.doc_span_end, index)
    }

    /// Shared allocation address of top-level block `index` for subtree-sharing verification.
    pub fn shared_block_addr(&self, index: usize) -> Option<usize> {
        let (_, _, rec) = self
            .state
            .tree
            .block_spot(self.profile.phase_table(), index)?;
        Some(Arc::as_ptr(rec) as usize)
    }

    /// Shared allocation address of the inline artifact of top-level block `index`.
    pub fn shared_inline_addr(&self, index: usize) -> Option<usize> {
        let (_, _, rec) = self
            .state
            .tree
            .block_spot(self.profile.phase_table(), index)?;
        rec.hosts.first().map(|h| Arc::as_ptr(&h.cache) as usize)
    }

    /// Shared allocation addresses of the semantic index roots `(defs, owners, hosts)`.
    pub fn shared_index_addrs(&self) -> (usize, usize, usize) {
        self.state.relations.shared_root_addrs()
    }

    /// Count of definition shards (`0..=4096`) pointer-shared with `other`.
    pub fn shared_index_leaves(&self, other: &Self) -> usize {
        self.state
            .relations
            .shared_def_leaves(&other.state.relations)
    }

    /// Physical UTF-8 byte segments of the first inline host of top-level block `index`.
    pub fn host_pieces_at(&self, index: usize) -> Vec<Bounds> {
        let Some((_, tile_start, rec)) = self
            .state
            .tree
            .block_spot(self.profile.phase_table(), index)
        else {
            return Vec::new();
        };
        rec.hosts
            .first()
            .map(|h| {
                let rel = h.slot.rel_bounds;
                vec![Bounds::new(tile_start + rel.start, tile_start + rel.end)]
            })
            .unwrap_or_default()
    }

    /// Resolve a link reference label against this snapshot's winning `Reference` definition.
    pub fn resolve_reference(&self, label: &str) -> Option<ResolvedRef> {
        let norm = crate::util::classes::normalize_label(label);
        self.state.relations.resolve_link(&norm)
    }

    /// Explicitly materialize the canonical [`Node`] AST (`O(n)` on-demand projection).
    pub fn materialize_ast(&self) -> Node {
        self.reader().materialize_ast()
    }

    /// Winning definitions `(DefKey, destination, title, abs_bounds)` sorted by key.
    #[doc(hidden)]
    pub fn resolved_defs(&self) -> Vec<(crate::contract::DefKey, String, Option<String>, Bounds)> {
        self.state
            .relations
            .resolved_defs()
            .into_iter()
            .map(|(def_id, owner, dest, title, rel_bounds)| {
                let piece_start = self
                    .state
                    .relations
                    .owner_order(owner)
                    .and_then(|ord| self.state.tree.piece_at_order_key(*ord))
                    .map_or(0, |(_, start, _)| start);
                (
                    def_id,
                    dest,
                    title,
                    Bounds::new(piece_start + rel_bounds.start, piece_start + rel_bounds.end),
                )
            })
            .collect()
    }

    /// `(BraTransfer, DelimTransfer)` seam summaries across all pieces in document order.
    #[doc(hidden)]
    pub fn piece_transfers(
        &self,
    ) -> Vec<(
        crate::kernel::seam::BraTransfer,
        crate::kernel::seam::DelimTransfer,
    )> {
        self.state
            .tree
            .records(0)
            .map(|rec| (rec.seam.bra.clone(), rec.seam.delim.clone()))
            .collect()
    }

    /// Loads `(resume_at, BraState)` at `host.start` from the live [`tree::TileTree`].
    #[doc(hidden)]
    pub fn load_host_bra_state(&self, host: Bounds) -> (usize, crate::kernel::probe::BraState) {
        let Some((piece_idx, piece_start, _)) = self.state.tree.piece_at_byte(host.start) else {
            return (host.start, crate::kernel::probe::BraState::default());
        };
        let chain_start = self
            .state
            .tree
            .chain_span_of(piece_idx, 0)
            .map_or(piece_idx, |r| r.start);
        let state = self.state.tree.compose_bra_in_chain(chain_start, piece_idx);
        (piece_start.max(host.start), state)
    }

    /// Advances `state` across kept Stage-A bracket subtrees in `[at, host_end)` in `O(log B)`.
    #[doc(hidden)]
    pub fn step_kept_bra_subtree(
        &self,
        at: usize,
        host_end: usize,
        state: &mut crate::kernel::probe::BraState,
    ) -> Option<usize> {
        use crate::kernel::probe::SpanOps;
        let tile_ahead = tree::TileAhead {
            store: &self.state.text,
            tree: &self.state.tree,
            relations: &self.state.relations,
        };
        tile_ahead.step_kept_bra_subtree(at, host_end, state)
    }

    /// Advances `state` across kept Stage-B delimiter subtrees in `[at, host_end)` in `O(log B)`.
    #[doc(hidden)]
    pub fn step_kept_delim_subtree(
        &self,
        at: usize,
        host_end: usize,
        state: &mut crate::kernel::probe::DelimState,
    ) -> Option<usize> {
        use crate::kernel::probe::SpanOps;
        let tile_ahead = tree::TileAhead {
            store: &self.state.text,
            tree: &self.state.tree,
            relations: &self.state.relations,
        };
        tile_ahead.step_kept_delim_subtree(at, host_end, state)
    }

    /// Convert UTF-8 byte [`Bounds`] into 1-based line/column [`Scope`] in `unit`.
    ///
    /// # Errors
    ///
    /// Returns [`SessionError::OutOfBounds`] or [`SessionError::NotCharBorder`] if invalid.
    pub fn scope_of(&self, bounds: Bounds, unit: Unit) -> Result<Scope, SessionError> {
        self.state.text.scope_of(bounds, unit)
    }
}

/// Single-writer incremental Markdown editing session.
#[derive(Debug)]
pub struct Session {
    current: Snapshot,
    unit: Unit,
    ids: IdSource,
    switches: FaultSwitch,
}

impl Session {
    /// Open a new session over `source` with `profile` using [`Unit::Utf8`] edit offsets.
    ///
    /// # Errors
    ///
    /// Returns [`SessionError`] if initialization fails.
    pub fn open(source: &str, profile: DialectProfile) -> Result<Self, SessionError> {
        Self::open_with_unit(source, profile, Unit::Utf8)
    }

    /// Open a new session over `source` with `profile` and edit coordinate `unit`.
    ///
    /// # Errors
    ///
    /// Returns [`SessionError`] if initialization fails.
    pub fn open_with_unit(
        source: &str,
        profile: DialectProfile,
        unit: Unit,
    ) -> Result<Self, SessionError> {
        Self::open_with_switches(source, profile, unit, FaultSwitch::default())
    }

    /// Open a session that reads with test-only `switches` from its first
    /// revision on.
    ///
    /// # Errors
    ///
    /// Returns [`SessionError`] if initialization fails.
    #[doc(hidden)]
    pub fn open_with_switches(
        source: &str,
        profile: DialectProfile,
        unit: Unit,
        switches: FaultSwitch,
    ) -> Result<Self, SessionError> {
        let shared_profile = profile.into_shared();
        let mut ids = IdSource::default();
        let (state, counters) = open_initial(source, &shared_profile, &mut ids, switches);
        let current = Snapshot {
            revision: Revision(1),
            profile: shared_profile,
            state: Arc::new(state),
            counters,
        };
        Ok(Self {
            current,
            unit,
            ids,
            switches,
        })
    }

    /// Open a session placing rope chunk cuts and CDC-safe piece cuts at `cuts`.
    ///
    /// # Errors
    ///
    /// Returns [`SessionError`] if initialization fails.
    #[doc(hidden)]
    pub fn open_with_forced_cuts(
        source: &str,
        profile: DialectProfile,
        cuts: &[usize],
    ) -> Result<Self, SessionError> {
        let shared_profile = profile.into_shared();
        let mut ids = IdSource::default();
        let (state, counters) = open_forced_cuts(source, &shared_profile, cuts, &mut ids);
        let current = Snapshot {
            revision: Revision(1),
            profile: shared_profile,
            state: Arc::new(state),
            counters,
        };
        Ok(Self {
            current,
            unit: Unit::Utf8,
            ids,
            switches: FaultSwitch::default(),
        })
    }

    /// Active coordinate unit for [`Self::submit_edits`].
    pub fn unit(&self) -> Unit {
        self.unit
    }

    /// Current committed document [`Revision`].
    pub fn revision(&self) -> Revision {
        self.current.revision
    }

    /// Configure test-only fault switches for negative/mutation verification (Spec §7.2.G).
    #[doc(hidden)]
    pub fn set_fault_switches(&mut self, switches: FaultSwitch) {
        self.switches = switches;
    }

    /// Return an immutable handle to the current revision snapshot.
    pub fn snapshot(&self) -> Snapshot {
        self.current.clone()
    }

    /// Atomically switch the session's active [`DialectProfile`] against `base_revision`.
    ///
    /// # Errors
    ///
    /// Returns [`SessionError::StaleRevision`] if `base_revision` is not current.
    pub fn set_profile(
        &mut self,
        base_revision: Revision,
        profile: DialectProfile,
    ) -> Result<(Snapshot, EditDiff), SessionError> {
        if base_revision != self.current.revision {
            return Err(SessionError::StaleRevision {
                expected: self.current.revision,
                actual: base_revision,
            });
        }
        if profile.id() == self.current.profile.id() {
            let mut noop_snap = self.current.clone();
            noop_snap.counters = Counters::default();
            return Ok((noop_snap, EditDiff::vacant(self.current.revision)));
        }

        let new_rev = Revision(self.current.revision.0 + 1);
        let new_shared = profile.into_shared();
        let (state, outcome, counters) = commit_transaction(
            CommitInput {
                prior: &self.current.state,
                new_text: self.current.state.text.clone(),
                pos_map: text::PositionMap::default(),
                old_profile: &self.current.profile,
                new_profile: &new_shared,
            },
            &mut self.ids,
            self.switches,
        );
        let snap = Snapshot {
            revision: new_rev,
            profile: new_shared,
            state: Arc::new(state),
            counters,
        };
        let diff = self.settle(&snap, outcome);
        self.current = snap.clone();
        Ok((snap, diff))
    }

    /// The diff from the current snapshot to `next`, of which the driver
    /// tells `outcome`.
    fn settle(&self, next: &Snapshot, outcome: Outcome) -> EditDiff {
        EditDiff {
            base_revision: self.current.revision,
            new_revision: next.revision,
            text_edits: outcome.text_edits,
            tiles: outcome.tiles,
            containers: outcome.containers,
        }
    }

    /// Atomically validate and commit `edits` (in [`Self::unit`]) against `base_revision`.
    ///
    /// # Errors
    ///
    /// Returns [`SessionError`] on stale revision, out-of-bounds or mid-scalar/mid-surrogate offsets,
    /// or overlapping/border-conflicting edits, leaving the session state unchanged.
    pub fn submit_edits(
        &mut self,
        base_revision: Revision,
        edits: &[Edit],
    ) -> Result<(Snapshot, EditDiff), SessionError> {
        self.submit_edits_in_unit(base_revision, self.unit, edits)
    }

    /// Atomically validate and commit `edits` expressed in explicit `unit` against `base_revision`.
    ///
    /// # Errors
    ///
    /// Returns [`SessionError`] on stale revision, out-of-bounds or mid-scalar/mid-surrogate offsets,
    /// or overlapping/border-conflicting edits, leaving the session state unchanged.
    pub fn submit_edits_in_unit(
        &mut self,
        base_revision: Revision,
        unit: Unit,
        edits: &[Edit],
    ) -> Result<(Snapshot, EditDiff), SessionError> {
        if base_revision != self.current.revision {
            return Err(SessionError::StaleRevision {
                expected: self.current.revision,
                actual: base_revision,
            });
        }

        let Some((new_text, pos_map)) =
            self.current
                .state
                .text
                .commit_batch_in_unit(base_revision, unit, edits)?
        else {
            let mut noop_snap = self.current.clone();
            noop_snap.counters = Counters::default();
            return Ok((noop_snap, EditDiff::vacant(base_revision)));
        };

        let new_rev = Revision(base_revision.0 + 1);
        let (state, outcome, counters) = commit_transaction(
            CommitInput {
                prior: &self.current.state,
                new_text,
                pos_map,
                old_profile: &self.current.profile,
                new_profile: &self.current.profile,
            },
            &mut self.ids,
            self.switches,
        );
        let snap = Snapshot {
            revision: new_rev,
            profile: Arc::clone(&self.current.profile),
            state: Arc::new(state),
            counters,
        };
        let diff = self.settle(&snap, outcome);
        self.current = snap.clone();
        Ok((snap, diff))
    }
}

/// One-shot canonical AST parse using the unified incremental engine core.
pub fn parse_oneshot(source: &str) -> Node {
    let session = Session::open(source, DialectProfile::core())
        .expect("canonical core profile open must succeed");
    session.snapshot().materialize_ast()
}
