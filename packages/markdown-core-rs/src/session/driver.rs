//! Incremental transaction driver (`ParseDriver`), windowed `BlockLevel` scanner,
//! `InlineLevel` segmented host runner, and `BlockTree` / `RelationIndex` coordinator.

use crate::ast::{Bounds, Destination, Kind, Node};
use crate::construct::{content, document, heading, string, text};
use crate::event::{Content, Event, Kind as EventKind, Name, Point};
use crate::parser::ParseState;
use crate::session::index::{DefKey, DefLookup, DefRecord, OrderKey, RelationIndex};
use crate::session::profile::{DialectProfile, Feature};
use crate::session::text::{PositionMap, TextStore};
use crate::session::tree::{
    BlockPiece, BlockRecord, BlockTree, CheckpointState, CombineKind, InlineData, InlineHostSlot,
};
use crate::session::{Counters, EditDiff, FallbackReason, HostId, OwnerId, Revision, Side};
use crate::state::{Name as StateName, State};
use crate::subtokenize::{divide_events, feed, subtokenize};
use crate::to_ast::{compile_tile, line_start_before_end};
use crate::tokenizer::{Container, Definitions, Tokenizer};
use crate::util::classes::normalize_label;
use crate::util::edit_map::EditMap;
use crate::util::slice::label;
use std::cell::Cell;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

const INIT_WIN_BYTES: usize = 1024;

/// Hidden test-only fault switches used to prove tests catch broken invariants (Spec §7.2.G).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct FaultSwitch {
    /// Disable block suffix reuse so incremental edits scan to EOF.
    pub no_reuse: bool,
    /// Drop unresolved miss reverse edges when recording inline host probes.
    pub drop_miss_deps: bool,
    /// Ignore open fenced-code state at blank-line tile checkpoints.
    pub weak_fence_check: bool,
}

/// Complete immutable state held inside a published [`crate::session::Snapshot`].
#[derive(Clone, Debug)]
pub(crate) struct DriverState {
    pub text: TextStore,
    pub tree: BlockTree,
    pub relations: RelationIndex,
    pub doc_span_end: usize,
}

/// Monotonic ID allocator owned by [`crate::session::DocumentSession`].
#[derive(Clone, Debug)]
pub(crate) struct IdSource {
    next_owner: u64,
    next_host: u64,
}

impl Default for IdSource {
    fn default() -> Self {
        Self {
            next_owner: 1,
            next_host: 1,
        }
    }
}

impl IdSource {
    fn alloc_owner(&mut self) -> OwnerId {
        let id = OwnerId(self.next_owner);
        self.next_owner += 1;
        id
    }

    fn alloc_host(&mut self) -> HostId {
        let id = HostId(self.next_host);
        self.next_host += 1;
        id
    }
}

struct RawHost {
    head_event_idx: usize,
    in_table_cell: bool,
    rel_pieces: Vec<Bounds>,
}

struct RawTile {
    tile_bytes: usize,
    read_ahead_bytes: usize,
    entry_state: CheckpointState,
    built_at_eof: bool,
    block_events: Arc<Vec<Event>>,
    raw_hosts: Vec<RawHost>,
    defs: Vec<DefRecord>,
}

/// Open a fresh session state from `source` and `profile` without whole-document flattening.
pub(crate) fn open_initial(
    source: &str,
    profile: &DialectProfile,
    ids: &mut IdSource,
    switches: FaultSwitch,
) -> (DriverState, Counters) {
    let text = TextStore::from_text(source);
    let mut counters = Counters::default();
    let doc_len = text.len_bytes();
    let doc_span_end = compute_doc_span_end(&text);

    if doc_len == 0 {
        counters.ran_to_eof = true;
        return (
            DriverState {
                text,
                tree: BlockTree::default(),
                relations: RelationIndex::default(),
                doc_span_end,
            },
            counters,
        );
    }

    let mut raw_tiles = Vec::new();
    let mut pos = 0usize;
    while pos < doc_len {
        let raw = scan_tile_at(&text, profile, pos, switches, &mut counters);
        pos += raw.tile_bytes;
        raw_tiles.push(raw);
    }
    counters.ran_to_eof = true;

    let ord_list = OrderKey::between(None, None, raw_tiles.len());
    let mut owner_orders = Vec::with_capacity(raw_tiles.len());
    let mut added_defs = Vec::new();
    for (raw, ord_key) in raw_tiles.iter().zip(ord_list) {
        let owner = ids.alloc_owner();
        if !raw.defs.is_empty() {
            added_defs.push((owner, ord_key.clone(), raw.defs.clone()));
        }
        owner_orders.push((owner, ord_key));
    }

    let mut relations = RelationIndex::default();
    if !added_defs.is_empty() {
        let outcome = relations.update_batch(&[], &added_defs);
        counters.semantic_key_count += outcome.touched_key_count;
        counters.index_updates += outcome.mutation_count;
    }

    let mut records = Vec::with_capacity(raw_tiles.len());
    let mut cur_byte = 0usize;
    let mut tile_buf = Vec::new();
    for (raw, (owner, ord_key)) in raw_tiles.into_iter().zip(owner_orders) {
        tile_buf.clear();
        text.read_into(
            Bounds::new(cur_byte, cur_byte + raw.tile_bytes),
            &mut tile_buf,
        );
        let at_doc_end = cur_byte + raw.tile_bytes == doc_len;

        let mut hosts = Vec::with_capacity(raw.raw_hosts.len());
        for rh in raw.raw_hosts {
            let host_id = ids.alloc_host();
            let host_env = HostEnv {
                tile_bytes: &tile_buf,
                block_events: &raw.block_events,
                profile,
                relations: &relations,
            };
            let data = run_inline_host(
                &host_env,
                rh.head_event_idx,
                rh.in_table_cell,
                &rh.rel_pieces,
                &mut counters,
            );
            let stored_probes = filter_probes(&data.probed_defs, &relations, switches);
            relations.record_host_probes(host_id, stored_probes);
            hosts.push(InlineHostSlot {
                host_id,
                head_event_idx: rh.head_event_idx,
                in_table_cell: rh.in_table_cell,
                rel_pieces: rh.rel_pieces,
                data,
            });
        }

        let (rel_metadata, rel_nodes) =
            compile_block_record(&raw.block_events, &hosts, &tile_buf, at_doc_end, profile);
        let (combine_kind, uses_blank_tail) =
            inspect_nodes(&rel_nodes, &raw.block_events, &tile_buf);
        counters.created_blocks += 1;
        cur_byte += raw.tile_bytes;

        records.push(Arc::new(BlockRecord {
            owner_id: owner,
            order_key: ord_key,
            tile_bytes: raw.tile_bytes,
            read_ahead_bytes: raw.read_ahead_bytes,
            entry_state: raw.entry_state,
            combine_kind,
            uses_blank_tail,
            built_at_eof: raw.built_at_eof,
            defs: raw.defs,
            block_events: raw.block_events,
            hosts,
            rel_metadata: rel_metadata.map(Arc::new),
            rel_nodes: Arc::new(rel_nodes),
        }));
    }

    let tree = BlockTree::from_records(&records);
    (
        DriverState {
            text,
            tree,
            relations,
            doc_span_end,
        },
        counters,
    )
}

type ReusableMap = BTreeMap<(usize, usize, usize, bool), (HostId, Arc<InlineData>)>;

/// Inputs to [`commit_transaction`].
pub(crate) struct CommitInput<'a> {
    pub prior: &'a DriverState,
    pub base_rev: Revision,
    pub new_rev: Revision,
    pub new_text: TextStore,
    pub pos_map: PositionMap,
    pub old_profile: &'a DialectProfile,
    pub new_profile: &'a DialectProfile,
}

struct RescanWindow {
    start_tile: usize,
    stop_tile: usize,
    req_new_end: usize,
}

struct HeldTile {
    owner_id: OwnerId,
    order_key: OrderKey,
    new_start: usize,
    raw: RawTile,
    slots: Vec<HeldSlot>,
}

enum HeldSlot {
    Reused(InlineHostSlot),
    Stale {
        host_id: HostId,
        head_event_idx: usize,
        in_table_cell: bool,
        rel_pieces: Vec<Bounds>,
    },
}

/// Execute the fixed 8-step incremental edit transaction.
#[allow(clippy::too_many_lines)]
pub(crate) fn commit_transaction(
    input: CommitInput<'_>,
    ids: &mut IdSource,
    switches: FaultSwitch,
) -> (DriverState, EditDiff, Counters) {
    let CommitInput {
        prior,
        base_rev,
        new_rev,
        new_text,
        pos_map,
        old_profile,
        new_profile,
    } = input;
    let mut counters = Counters::default();
    let new_len = new_text.len_bytes();
    let doc_span_end = compute_doc_span_end(&new_text);

    // Handle profile switch or empty old/new document cleanly.
    if old_profile.id() != new_profile.id() {
        counters.full_fallbacks += 1;
        counters
            .fallback_reasons
            .push(FallbackReason::ProfileSwitch);
        let mut relations = RelationIndex::default();
        let mut removed_owners = Vec::new();
        for (old_start, rec) in prior.tree.iter_tiles() {
            removed_owners.push((
                rec.owner_id,
                Bounds::new(old_start, old_start + rec.tile_bytes),
            ));
        }
        let (rebuilt, sub_counters) = rebuild_all_on_text(
            new_text,
            doc_span_end,
            new_profile,
            &mut relations,
            ids,
            switches,
        );
        add_sub_counters(&mut counters, &sub_counters);
        let mut inserted_owners = Vec::new();
        for (new_start, rec) in rebuilt.tree.iter_tiles() {
            inserted_owners.push((
                rec.owner_id,
                Bounds::new(new_start, new_start + rec.tile_bytes),
            ));
        }
        let diff = EditDiff {
            base_revision: base_rev,
            new_revision: new_rev,
            text_edits: pos_map.edits,
            removed_owners,
            inserted_owners,
            replaced_owners: Vec::new(),
            semantic_owners: Vec::new(),
        };
        return (rebuilt, diff, counters);
    }

    if new_len == 0 {
        let mut removed_owners = Vec::new();
        for (old_start, rec) in prior.tree.iter_tiles() {
            removed_owners.push((
                rec.owner_id,
                Bounds::new(old_start, old_start + rec.tile_bytes),
            ));
        }
        counters.ran_to_eof = true;
        let state = DriverState {
            text: new_text,
            tree: BlockTree::default(),
            relations: RelationIndex::default(),
            doc_span_end: 0,
        };
        let diff = EditDiff {
            base_revision: base_rev,
            new_revision: new_rev,
            text_edits: pos_map.edits,
            removed_owners,
            inserted_owners: Vec::new(),
            replaced_owners: Vec::new(),
            semantic_owners: Vec::new(),
        };
        return (state, diff, counters);
    }

    let old_tile_count = prior.tree.tile_count();
    if old_tile_count == 0 {
        let mut relations = RelationIndex::default();
        let (rebuilt, sub_counters) = rebuild_all_on_text(
            new_text,
            doc_span_end,
            new_profile,
            &mut relations,
            ids,
            switches,
        );
        add_sub_counters(&mut counters, &sub_counters);
        let mut inserted_owners = Vec::new();
        for (new_start, rec) in rebuilt.tree.iter_tiles() {
            inserted_owners.push((
                rec.owner_id,
                Bounds::new(new_start, new_start + rec.tile_bytes),
            ));
        }
        let diff = EditDiff {
            base_revision: base_rev,
            new_revision: new_rev,
            text_edits: pos_map.edits,
            removed_owners: Vec::new(),
            inserted_owners,
            replaced_owners: Vec::new(),
            semantic_owners: Vec::new(),
        };
        return (state_with_eof(rebuilt), diff, counters);
    }

    // Check if an edit touched a document-initial frontmatter envelope (`RootEnvelope`).
    if let Some((_, first_rec)) = prior.tree.tile_at(0) {
        let had_meta = first_rec.rel_metadata.is_some();
        let touches_zero = pos_map
            .edits
            .first()
            .is_some_and(|e| e.old_range.start == 0 || e.old_range.start <= first_rec.tile_bytes);
        if had_meta && touches_zero && first_rec.tile_bytes == prior.text.len_bytes() {
            counters.fallback_reasons.push(FallbackReason::RootEnvelope);
        }
    }

    // Step 2: Map edits to initial rescan windows over `prior.tree`.
    let windows = build_rescan_windows(prior, &new_text, &pos_map, new_profile);

    let mut pieces: Vec<Arc<BlockPiece>> = Vec::new();
    let mut cur_new_pos = 0usize;
    let mut old_idx = 0usize;
    let mut win_cursor = 0usize;

    let mut removed_owners: Vec<(OwnerId, Bounds)> = Vec::new();
    let mut inserted_owners: Vec<(OwnerId, Bounds)> = Vec::new();
    let mut replaced_owners: Vec<(OwnerId, Bounds, Bounds)> = Vec::new();
    let mut removed_def_owners: Vec<OwnerId> = Vec::new();
    let mut added_def_owners: Vec<(OwnerId, OrderKey, Vec<DefRecord>)> = Vec::new();
    let mut relations = prior.relations.clone();

    // Deferred newly scanned tiles awaiting post-index inline resolution, keyed by piece index.
    let mut held_batches: Vec<(usize, Vec<HeldTile>)> = Vec::new();

    while win_cursor < windows.len() {
        let mut win_start = windows[win_cursor].start_tile;
        let mut win_stop = windows[win_cursor].stop_tile;
        let mut req_new_end = windows[win_cursor].req_new_end;
        win_cursor += 1;

        if win_start < old_idx {
            win_start = old_idx;
        }
        if win_start > old_idx {
            let count = win_start - old_idx;
            let before_len = pieces.len();
            prior
                .tree
                .collect_tile_range(old_idx, win_start, &mut pieces);
            for piece in &pieces[before_len..] {
                cur_new_pos += piece_bytes(piece);
            }
            counters.reused_blocks += count;
            old_idx = win_start;
        }

        let left_key = if old_idx > 0 {
            prior
                .tree
                .tile_at(old_idx - 1)
                .map(|(_, r)| r.order_key.clone())
        } else {
            None
        };

        let mut old_removed_in_win: Vec<(usize, Arc<BlockRecord>)> = Vec::new();
        let mut raw_scanned_in_win: Vec<(usize, RawTile)> = Vec::new();

        loop {
            while old_idx < old_tile_count {
                let (o_start, o_rec) = prior.tree.tile_at(old_idx).expect("valid old tile");
                let shifted_o_start = pos_map.old_to_new(o_start, Side::Right);
                if old_idx < win_stop || shifted_o_start < cur_new_pos {
                    old_removed_in_win.push((o_start, Arc::clone(o_rec)));
                    old_idx += 1;
                } else {
                    break;
                }
            }

            // Absorb next window if our scan reached or passed its start tile.
            while win_cursor < windows.len() && windows[win_cursor].start_tile <= old_idx {
                win_stop = win_stop.max(windows[win_cursor].stop_tile);
                req_new_end = req_new_end.max(windows[win_cursor].req_new_end);
                win_cursor += 1;
            }

            if cur_new_pos >= new_len {
                while old_idx < old_tile_count {
                    let (o_start, o_rec) = prior.tree.tile_at(old_idx).expect("valid old tile");
                    old_removed_in_win.push((o_start, Arc::clone(o_rec)));
                    old_idx += 1;
                }
                counters.ran_to_eof = true;
                break;
            }

            let can_splice =
                if switches.no_reuse || cur_new_pos < req_new_end || old_idx >= old_tile_count {
                    false
                } else {
                    let (o_start, o_rec) = prior.tree.tile_at(old_idx).expect("valid old tile");
                    let shifted_start = pos_map.old_to_new(o_start, Side::Right);
                    let expected_cp = CheckpointState {
                        profile_id: new_profile.id(),
                        at_doc_start: cur_new_pos == 0,
                    };
                    shifted_start == cur_new_pos
                        && o_rec.entry_state == expected_cp
                        && !(o_rec.built_at_eof && cur_new_pos + o_rec.tile_bytes < new_len)
                        && !can_fuse_with_next(
                            raw_scanned_in_win.last().map(|(_, r)| r),
                            &new_text,
                            cur_new_pos,
                            o_rec,
                            new_profile,
                        )
                };

            if can_splice {
                break;
            }

            let raw = scan_tile_at(&new_text, new_profile, cur_new_pos, switches, &mut counters);
            let start_at = cur_new_pos;
            cur_new_pos += raw.tile_bytes;
            raw_scanned_in_win.push((start_at, raw));
        }

        let right_key = if old_idx < old_tile_count {
            prior
                .tree
                .tile_at(old_idx)
                .map(|(_, r)| r.order_key.clone())
        } else {
            None
        };

        let new_ord_list = OrderKey::between(
            left_key.as_ref(),
            right_key.as_ref(),
            raw_scanned_in_win.len(),
        );

        // Match reusable untouched InlineHostSlots inside rebuilt tiles (e.g. E03).
        let mut reusable_old_hosts: ReusableMap = BTreeMap::new();
        let mut all_old_hosts: Vec<HostId> = Vec::new();
        for (o_start, o_rec) in &old_removed_in_win {
            removed_def_owners.push(o_rec.owner_id);
            for h in &o_rec.hosts {
                all_old_hosts.push(h.host_id);
                if let (Some(first_p), Some(last_p)) = (h.rel_pieces.first(), h.rel_pieces.last()) {
                    let abs_old = Bounds::new(o_start + first_p.start, o_start + last_p.end);
                    if !old_bounds_touched(&pos_map, abs_old) {
                        let abs_new_start = pos_map.old_to_new(abs_old.start, Side::Right);
                        let abs_new_end = abs_new_start + (abs_old.end - abs_old.start);
                        reusable_old_hosts.insert(
                            (abs_new_start, abs_new_end, first_p.start, h.in_table_cell),
                            (h.host_id, Arc::clone(&h.data)),
                        );
                    }
                }
            }
        }

        let lone_replacement = old_removed_in_win.len() == 1 && raw_scanned_in_win.len() == 1;
        let mut kept_hosts = BTreeSet::new();
        let mut held_tiles = Vec::with_capacity(raw_scanned_in_win.len());

        for (idx, ((t_start, raw), ord_key)) in
            raw_scanned_in_win.into_iter().zip(new_ord_list).enumerate()
        {
            let owner_id = if lone_replacement && idx == 0 {
                let (o_start, ref o_rec) = old_removed_in_win[0];
                replaced_owners.push((
                    o_rec.owner_id,
                    Bounds::new(o_start, o_start + o_rec.tile_bytes),
                    Bounds::new(t_start, t_start + raw.tile_bytes),
                ));
                o_rec.owner_id
            } else {
                let fresh = ids.alloc_owner();
                inserted_owners.push((fresh, Bounds::new(t_start, t_start + raw.tile_bytes)));
                fresh
            };

            if !raw.defs.is_empty() {
                added_def_owners.push((owner_id, ord_key.clone(), raw.defs.clone()));
            }

            let mut slots = Vec::with_capacity(raw.raw_hosts.len());
            for rh in &raw.raw_hosts {
                let reused =
                    if let (Some(fp), Some(lp)) = (rh.rel_pieces.first(), rh.rel_pieces.last()) {
                        reusable_old_hosts.remove(&(
                            t_start + fp.start,
                            t_start + lp.end,
                            fp.start,
                            rh.in_table_cell,
                        ))
                    } else {
                        None
                    };

                if let Some((hid, data)) = reused {
                    kept_hosts.insert(hid);
                    counters.reused_inlines += 1;
                    slots.push(HeldSlot::Reused(InlineHostSlot {
                        host_id: hid,
                        head_event_idx: rh.head_event_idx,
                        in_table_cell: rh.in_table_cell,
                        rel_pieces: rh.rel_pieces.clone(),
                        data,
                    }));
                } else {
                    let hid = ids.alloc_host();
                    slots.push(HeldSlot::Stale {
                        host_id: hid,
                        head_event_idx: rh.head_event_idx,
                        in_table_cell: rh.in_table_cell,
                        rel_pieces: rh.rel_pieces.clone(),
                    });
                }
            }

            held_tiles.push(HeldTile {
                owner_id,
                order_key: ord_key,
                new_start: t_start,
                raw,
                slots,
            });
        }

        if !lone_replacement {
            for (o_start, o_rec) in &old_removed_in_win {
                removed_owners.push((
                    o_rec.owner_id,
                    Bounds::new(*o_start, o_start + o_rec.tile_bytes),
                ));
            }
        }

        for hid in all_old_hosts {
            if !kept_hosts.contains(&hid) {
                relations.withdraw_host(hid);
            }
        }

        if !held_tiles.is_empty() {
            let slot_idx = pieces.len();
            pieces.push(Arc::new(BlockPiece::Records(Vec::new())));
            held_batches.push((slot_idx, held_tiles));
        }
    }

    if old_idx < old_tile_count {
        let count = old_tile_count - old_idx;
        prior
            .tree
            .collect_tile_range(old_idx, old_tile_count, &mut pieces);
        counters.reused_blocks += count;
    }

    // Step 3 & 4: Update RelationIndex atomically across the whole batch.
    let outcome = if !removed_def_owners.is_empty() || !added_def_owners.is_empty() {
        relations.update_batch(&removed_def_owners, &added_def_owners)
    } else {
        crate::session::index::IndexOutcome::default()
    };
    counters.semantic_key_count += outcome.touched_key_count;
    counters.index_updates += outcome.mutation_count;

    // Step 5 & 6: Resolve direct stale hosts and remote presence-invalidated hosts inside held tiles.
    let mut handled_remote: BTreeSet<HostId> = BTreeSet::new();
    let mut tile_buf = Vec::new();

    for (piece_idx, batch) in held_batches {
        let mut built_recs = Vec::with_capacity(batch.len());
        for pt in batch {
            tile_buf.clear();
            new_text.read_into(
                Bounds::new(pt.new_start, pt.new_start + pt.raw.tile_bytes),
                &mut tile_buf,
            );
            let at_doc_end = pt.new_start + pt.raw.tile_bytes == new_len;
            let mut hosts = Vec::with_capacity(pt.slots.len());

            for slot in pt.slots {
                match slot {
                    HeldSlot::Reused(mut prior_slot) => {
                        if outcome.presence_hosts.contains(&prior_slot.host_id) {
                            handled_remote.insert(prior_slot.host_id);
                            counters.remote_hosts += 1;
                            counters.reused_inlines = counters.reused_inlines.saturating_sub(1);
                            let host_env = HostEnv {
                                tile_bytes: &tile_buf,
                                block_events: &pt.raw.block_events,
                                profile: new_profile,
                                relations: &relations,
                            };
                            let data = run_inline_host(
                                &host_env,
                                prior_slot.head_event_idx,
                                prior_slot.in_table_cell,
                                &prior_slot.rel_pieces,
                                &mut counters,
                            );
                            let stored = filter_probes(&data.probed_defs, &relations, switches);
                            relations.record_host_probes(prior_slot.host_id, stored);
                            prior_slot.data = data;
                        }
                        hosts.push(prior_slot);
                    }
                    HeldSlot::Stale {
                        host_id,
                        head_event_idx,
                        in_table_cell,
                        rel_pieces,
                    } => {
                        let host_env = HostEnv {
                            tile_bytes: &tile_buf,
                            block_events: &pt.raw.block_events,
                            profile: new_profile,
                            relations: &relations,
                        };
                        let data = run_inline_host(
                            &host_env,
                            head_event_idx,
                            in_table_cell,
                            &rel_pieces,
                            &mut counters,
                        );
                        let stored = filter_probes(&data.probed_defs, &relations, switches);
                        relations.record_host_probes(host_id, stored);
                        hosts.push(InlineHostSlot {
                            host_id,
                            head_event_idx,
                            in_table_cell,
                            rel_pieces,
                            data,
                        });
                    }
                }
            }

            let (rel_metadata, rel_nodes) = compile_block_record(
                &pt.raw.block_events,
                &hosts,
                &tile_buf,
                at_doc_end,
                new_profile,
            );
            let (combine_kind, uses_blank_tail) =
                inspect_nodes(&rel_nodes, &pt.raw.block_events, &tile_buf);
            counters.created_blocks += 1;

            built_recs.push(Arc::new(BlockRecord {
                owner_id: pt.owner_id,
                order_key: pt.order_key,
                tile_bytes: pt.raw.tile_bytes,
                read_ahead_bytes: pt.raw.read_ahead_bytes,
                entry_state: pt.raw.entry_state,
                combine_kind,
                uses_blank_tail,
                built_at_eof: pt.raw.built_at_eof,
                defs: pt.raw.defs,
                block_events: pt.raw.block_events,
                hosts,
                rel_metadata: rel_metadata.map(Arc::new),
                rel_nodes: Arc::new(rel_nodes),
            }));
        }
        pieces[piece_idx] = Arc::new(BlockPiece::Records(built_recs));
    }

    let mut tree = BlockTree::assemble(pieces);

    // Handle remote hosts residing in untouched BlockTree tiles!
    let left_presence: BTreeSet<HostId> = outcome
        .presence_hosts
        .difference(&handled_remote)
        .copied()
        .collect();
    let all_remote_interest: BTreeSet<HostId> =
        left_presence.union(&outcome.value_hosts).copied().collect();

    let mut semantic_owners = Vec::new();
    if !all_remote_interest.is_empty() {
        let mut updates: Vec<(usize, Arc<BlockRecord>)> = Vec::new();
        for (tile_idx, (t_start, rec)) in tree.iter_tiles().into_iter().enumerate() {
            let has_presence = rec.hosts.iter().any(|h| left_presence.contains(&h.host_id));
            let has_value = rec
                .hosts
                .iter()
                .any(|h| outcome.value_hosts.contains(&h.host_id));
            if !has_presence && !has_value {
                continue;
            }
            semantic_owners.push((rec.owner_id, Bounds::new(t_start, t_start + rec.tile_bytes)));
            if !has_presence {
                continue;
            }

            tile_buf.clear();
            new_text.read_into(
                Bounds::new(t_start, t_start + rec.tile_bytes),
                &mut tile_buf,
            );
            let at_doc_end = t_start + rec.tile_bytes == new_len;
            let mut new_hosts = Vec::with_capacity(rec.hosts.len());
            for h in &rec.hosts {
                if left_presence.contains(&h.host_id) {
                    counters.remote_hosts += 1;
                    let host_env = HostEnv {
                        tile_bytes: &tile_buf,
                        block_events: &rec.block_events,
                        profile: new_profile,
                        relations: &relations,
                    };
                    let data = run_inline_host(
                        &host_env,
                        h.head_event_idx,
                        h.in_table_cell,
                        &h.rel_pieces,
                        &mut counters,
                    );
                    let stored = filter_probes(&data.probed_defs, &relations, switches);
                    relations.record_host_probes(h.host_id, stored);
                    new_hosts.push(InlineHostSlot {
                        host_id: h.host_id,
                        head_event_idx: h.head_event_idx,
                        in_table_cell: h.in_table_cell,
                        rel_pieces: h.rel_pieces.clone(),
                        data,
                    });
                } else {
                    counters.reused_inlines += 1;
                    new_hosts.push(h.clone());
                }
            }

            let (rel_metadata, rel_nodes) = compile_block_record(
                &rec.block_events,
                &new_hosts,
                &tile_buf,
                at_doc_end,
                new_profile,
            );
            let mut fresh_rec = (**rec).clone();
            fresh_rec.hosts = new_hosts;
            fresh_rec.rel_metadata = rel_metadata.map(Arc::new);
            fresh_rec.rel_nodes = Arc::new(rel_nodes);
            updates.push((tile_idx, Arc::new(fresh_rec)));
        }

        for (tile_idx, next_rec) in updates {
            tree = tree.replace_tile(tile_idx, &next_rec);
        }
    }

    let diff = EditDiff {
        base_revision: base_rev,
        new_revision: new_rev,
        text_edits: pos_map.edits,
        removed_owners,
        inserted_owners,
        replaced_owners,
        semantic_owners,
    };

    (
        DriverState {
            text: new_text,
            tree,
            relations,
            doc_span_end,
        },
        diff,
        counters,
    )
}

fn state_with_eof(state: DriverState) -> DriverState {
    state
}

fn add_sub_counters(dst: &mut Counters, sub: &Counters) {
    dst.scanned_bytes += sub.scanned_bytes;
    dst.failed_probe_bytes += sub.failed_probe_bytes;
    dst.block_lines += sub.block_lines;
    dst.inline_hosts += sub.inline_hosts;
    dst.inline_bytes += sub.inline_bytes;
    dst.ref_lookups += sub.ref_lookups;
    dst.semantic_key_count += sub.semantic_key_count;
    dst.created_blocks += sub.created_blocks;
    dst.created_inlines += sub.created_inlines;
    dst.index_updates += sub.index_updates;
    dst.ran_to_eof |= sub.ran_to_eof;
}

fn rebuild_all_on_text(
    text: TextStore,
    doc_span_end: usize,
    profile: &DialectProfile,
    relations: &mut RelationIndex,
    ids: &mut IdSource,
    switches: FaultSwitch,
) -> (DriverState, Counters) {
    let mut counters = Counters::default();
    let doc_len = text.len_bytes();
    let mut raw_tiles = Vec::new();
    let mut pos = 0usize;
    while pos < doc_len {
        let raw = scan_tile_at(&text, profile, pos, switches, &mut counters);
        pos += raw.tile_bytes;
        raw_tiles.push(raw);
    }
    counters.ran_to_eof = true;

    let ord_list = OrderKey::between(None, None, raw_tiles.len());
    let mut owner_orders = Vec::with_capacity(raw_tiles.len());
    let mut added_defs = Vec::new();
    for (raw, ord_key) in raw_tiles.iter().zip(ord_list) {
        let owner = ids.alloc_owner();
        if !raw.defs.is_empty() {
            added_defs.push((owner, ord_key.clone(), raw.defs.clone()));
        }
        owner_orders.push((owner, ord_key));
    }

    if !added_defs.is_empty() {
        let outcome = relations.update_batch(&[], &added_defs);
        counters.semantic_key_count += outcome.touched_key_count;
        counters.index_updates += outcome.mutation_count;
    }

    let mut records = Vec::with_capacity(raw_tiles.len());
    let mut cur_byte = 0usize;
    let mut tile_buf = Vec::new();
    for (raw, (owner, ord_key)) in raw_tiles.into_iter().zip(owner_orders) {
        tile_buf.clear();
        text.read_into(
            Bounds::new(cur_byte, cur_byte + raw.tile_bytes),
            &mut tile_buf,
        );
        let at_doc_end = cur_byte + raw.tile_bytes == doc_len;

        let mut hosts = Vec::with_capacity(raw.raw_hosts.len());
        for rh in raw.raw_hosts {
            let host_id = ids.alloc_host();
            let host_env = HostEnv {
                tile_bytes: &tile_buf,
                block_events: &raw.block_events,
                profile,
                relations,
            };
            let data = run_inline_host(
                &host_env,
                rh.head_event_idx,
                rh.in_table_cell,
                &rh.rel_pieces,
                &mut counters,
            );
            let stored = filter_probes(&data.probed_defs, relations, switches);
            relations.record_host_probes(host_id, stored);
            hosts.push(InlineHostSlot {
                host_id,
                head_event_idx: rh.head_event_idx,
                in_table_cell: rh.in_table_cell,
                rel_pieces: rh.rel_pieces,
                data,
            });
        }

        let (rel_metadata, rel_nodes) =
            compile_block_record(&raw.block_events, &hosts, &tile_buf, at_doc_end, profile);
        let (combine_kind, uses_blank_tail) =
            inspect_nodes(&rel_nodes, &raw.block_events, &tile_buf);
        counters.created_blocks += 1;
        cur_byte += raw.tile_bytes;

        records.push(Arc::new(BlockRecord {
            owner_id: owner,
            order_key: ord_key,
            tile_bytes: raw.tile_bytes,
            read_ahead_bytes: raw.read_ahead_bytes,
            entry_state: raw.entry_state,
            combine_kind,
            uses_blank_tail,
            built_at_eof: raw.built_at_eof,
            defs: raw.defs,
            block_events: raw.block_events,
            hosts,
            rel_metadata: rel_metadata.map(Arc::new),
            rel_nodes: Arc::new(rel_nodes),
        }));
    }

    let tree = BlockTree::from_records(&records);
    (
        DriverState {
            text,
            tree,
            relations: core::mem::take(relations),
            doc_span_end,
        },
        counters,
    )
}

fn filter_probes(
    probes: &[DefKey],
    relations: &RelationIndex,
    switches: FaultSwitch,
) -> Vec<DefKey> {
    if !switches.drop_miss_deps {
        return probes.to_vec();
    }
    probes
        .iter()
        .filter(|k| match k {
            DefKey::LinkRef(id) => relations.has_link(id),
            DefKey::Footnote(id) => relations.has_note(id),
        })
        .cloned()
        .collect()
}

fn piece_bytes(piece: &BlockPiece) -> usize {
    match piece {
        BlockPiece::Node1(n1) => n1.bytes(),
        BlockPiece::Leaf(leaf) => leaf.bytes(),
        BlockPiece::Records(recs) => recs.iter().map(|r| r.tile_bytes).sum(),
    }
}

fn old_bounds_touched(pos_map: &PositionMap, old_bounds: Bounds) -> bool {
    for edit in &pos_map.edits {
        if edit.old_range.start == edit.old_range.end {
            if edit.old_range.start >= old_bounds.start && edit.old_range.start < old_bounds.end {
                return true;
            }
        } else if edit.old_range.start < old_bounds.end && edit.old_range.end > old_bounds.start {
            return true;
        }
    }
    false
}

fn build_rescan_windows(
    prior: &DriverState,
    new_text: &TextStore,
    pos_map: &PositionMap,
    profile: &DialectProfile,
) -> Vec<RescanWindow> {
    let tile_count = prior.tree.tile_count();
    let new_len = new_text.len_bytes();
    let mut raw_wins: Vec<RescanWindow> = Vec::with_capacity(pos_map.edits.len());

    for edit in &pos_map.edits {
        let o_s = edit.old_range.start;
        let o_e = edit.old_range.end;
        let n_e = edit.new_range.end;

        let mut start_tile = match prior.tree.tile_at_byte(o_s) {
            Some((idx, t_start, rec)) => {
                if o_s == t_start + rec.tile_bytes && idx + 1 < tile_count {
                    idx + 1
                } else {
                    idx
                }
            }
            None => tile_count.saturating_sub(1),
        };

        let mut stop_tile = if o_e <= o_s {
            start_tile
        } else {
            match prior.tree.tile_at_byte(o_e) {
                Some((idx, t_start, _)) => {
                    if o_e == t_start {
                        idx
                    } else {
                        (idx + 1).min(tile_count)
                    }
                }
                None => tile_count,
            }
        };

        // Rewind predecessor tiles if lookahead, blank-line border, or cross-blank interaction requires it.
        while start_tile > 0 {
            let prev_idx = start_tile - 1;
            let (p_old_start, p_rec) = prior.tree.tile_at(prev_idx).expect("prev tile");
            let p_old_end = p_old_start + p_rec.tile_bytes;
            let p_new_start = pos_map.old_to_new(p_old_start, Side::Right);
            let p_new_end = p_new_start + p_rec.tile_bytes;

            let horizon_hit =
                p_rec.read_ahead_bytes > 0 && p_old_end + p_rec.read_ahead_bytes >= o_s;
            let no_blank_end = !store_ends_with_blank_line(new_text, p_new_start, p_new_end);
            let eof_extended = p_rec.built_at_eof && p_new_end < new_len;
            let next_interacts = predecessor_interacts_at(p_rec, new_text, p_new_end, profile);

            if horizon_hit || no_blank_end || eof_extended || next_interacts {
                start_tile = prev_idx;
            } else {
                break;
            }
        }

        // Also check any earlier tile whose wide `read_ahead_bytes` (e.g. unclosed `%%`) crossed `o_s`!
        if start_tile > 0 {
            for idx in 0..start_tile {
                let (t_start, rec) = prior.tree.tile_at(idx).expect("tile");
                if rec.read_ahead_bytes > 0
                    && t_start + rec.tile_bytes + rec.read_ahead_bytes >= o_s
                {
                    start_tile = idx;
                    break;
                }
            }
        }

        stop_tile = stop_tile.max(start_tile);
        raw_wins.push(RescanWindow {
            start_tile,
            stop_tile,
            req_new_end: n_e,
        });
    }

    let mut fused: Vec<RescanWindow> = Vec::with_capacity(raw_wins.len());
    for win in raw_wins {
        if let Some(last) = fused.last_mut() {
            if win.start_tile <= last.stop_tile {
                last.stop_tile = last.stop_tile.max(win.stop_tile);
                last.req_new_end = last.req_new_end.max(win.req_new_end);
                continue;
            }
        }
        fused.push(win);
    }
    fused
}

fn store_ends_with_blank_line(store: &TextStore, start: usize, end: usize) -> bool {
    if end <= start || end > store.len_bytes() {
        return false;
    }
    let last_b = store.byte_at(end - 1);
    if !matches!(last_b, Some(b'\n' | b'\r')) {
        return false;
    }
    let mut cur = end - 1;
    if last_b == Some(b'\n') && cur > start && store.byte_at(cur - 1) == Some(b'\r') {
        cur -= 1;
    }
    while cur > start {
        match store.byte_at(cur - 1) {
            Some(b'\n' | b'\r') => return true,
            Some(b' ' | b'\t') => cur -= 1,
            _ => return false,
        }
    }
    true
}

fn predecessor_interacts_at(
    p_rec: &BlockRecord,
    store: &TextStore,
    at_byte: usize,
    profile: &DialectProfile,
) -> bool {
    let len = store.len_bytes();
    if at_byte >= len {
        return false;
    }
    let l_end = store.next_line_end(at_byte);
    let mut line = Vec::new();
    store.read_into(Bounds::new(at_byte, l_end.min(at_byte + 256)), &mut line);

    if is_blank_slice(&line) {
        return true;
    }
    if profile.has(Feature::DefinitionLists) && crate::construct::definition_body::marks(&line, 0) {
        return true;
    }
    let (indent_cols, first_b) = line_indent_and_first(&line, 0);
    match p_rec.combine_kind {
        CombineKind::Plain => false,
        CombineKind::List { unanchored, .. } => {
            indent_cols >= 2
                || matches!(first_b, Some(b'*' | b'+' | b'-' | b'0'..=b'9'))
                || (unanchored
                    && profile.has(Feature::BlockIdentifiers)
                    && starts_like_block_id(&line, 0))
        }
        CombineKind::DefList => profile.has(Feature::DefinitionLists),
        CombineKind::Anchorable => {
            profile.has(Feature::BlockIdentifiers) && starts_like_block_id(&line, 0)
        }
    }
}

fn can_fuse_with_next(
    prev_raw: Option<&RawTile>,
    store: &TextStore,
    next_byte: usize,
    next_rec: &BlockRecord,
    profile: &DialectProfile,
) -> bool {
    let Some(raw) = prev_raw else {
        return false;
    };
    let last_block = last_top_block_name(&raw.block_events);
    if matches!(last_block, Some(Name::ListOrdered | Name::ListUnordered))
        && matches!(next_rec.combine_kind, CombineKind::List { .. })
    {
        return true;
    }
    if last_block == Some(Name::DefinitionList) && next_rec.combine_kind == CombineKind::DefList {
        return true;
    }
    if profile.has(Feature::BlockIdentifiers)
        && matches!(
            last_block,
            Some(Name::ListOrdered | Name::ListUnordered | Name::BlockQuote | Name::Table)
        )
    {
        let mut peek = Vec::new();
        store.read_into(
            Bounds::new(next_byte, (next_byte + 128).min(store.len_bytes())),
            &mut peek,
        );
        if starts_like_block_id(&peek, 0) {
            return true;
        }
    }
    false
}

/// Scan a single self-contained top-level tile starting at `tile_start` in `store`.
#[allow(clippy::too_many_lines)]
fn scan_tile_at(
    store: &TextStore,
    profile: &DialectProfile,
    tile_start: usize,
    switches: FaultSwitch,
    counters: &mut Counters,
) -> RawTile {
    let doc_len = store.len_bytes();
    let entry_state = CheckpointState {
        profile_id: profile.id(),
        at_doc_start: tile_start == 0,
    };

    let mut win_aim = INIT_WIN_BYTES;
    let mut window: Vec<u8> = Vec::new();
    let mut loaded_end = tile_start;

    loop {
        let mut aim_end = (tile_start + win_aim).min(doc_len);
        if aim_end < doc_len {
            aim_end = store.next_line_end(aim_end);
        }
        if aim_end > loaded_end {
            store.read_into(Bounds::new(loaded_end, aim_end), &mut window);
            loaded_end = aim_end;
        }
        let win_at_eof = loaded_end == doc_len;

        let parse_state = ParseState {
            bytes: &window,
            definitions: Definitions::default(),
            profile: Some(profile),
            lookup: None,
            max_seen: Cell::new(0),
            lookup_calls: Cell::new(0),
        };
        let mut tok = Tokenizer::new(
            Point {
                line: 1,
                column: 1,
                index: 0,
                vs: 0,
            },
            &parse_state,
        );
        let mut state = State::Next(StateName::Document(if entry_state.at_doc_start {
            document::Step::Start
        } else {
            document::Step::StartPastFrontmatter
        }));

        let mut cur = 0usize;
        let mut lines_fed = 0usize;
        let mut saw_filled = false;
        let mut need_wider = false;
        let mut cut_rel = window.len();
        let mut cut_at_eof = win_at_eof;

        while cur < window.len() {
            let mut l_end = raw_line_end(&window, cur);
            let has_break = ends_with_break(&window[cur..l_end]);
            if !has_break && !win_at_eof {
                need_wider = true;
                break;
            }
            // Ensure `definition_term::near` has 2 lookahead lines in `window`!
            if profile.has(Feature::DefinitionLists)
                && !win_at_eof
                && lines_available(&window, cur) < 3
            {
                need_wider = true;
                break;
            }

            let raw_blank = is_blank_slice(&window[cur..l_end]);
            state = tok.push((cur, 0), (l_end, 0), state);
            lines_fed += 1;

            if parse_state.max_seen.get() >= window.len() && !win_at_eof {
                need_wider = true;
                break;
            }

            if l_end == window.len() && win_at_eof {
                cut_rel = l_end;
                cut_at_eof = true;
                break;
            }

            if state == State::Next(StateName::Document(document::Step::FlowEnd)) {
                state = document::settle_line_end(&mut tok);
                if parse_state.max_seen.get() >= window.len() && !win_at_eof {
                    need_wider = true;
                    break;
                }
            }

            if !raw_blank {
                saw_filled = true;
                cur = l_end;
                continue;
            }

            if saw_filled
                && state == State::Next(StateName::Document(document::Step::ContainerOldBefore))
            {
                let mut done_scan = false;
                // Absorb any additional contiguous blank lines before deciding cut!
                loop {
                    if l_end == window.len() {
                        if win_at_eof {
                            cut_rel = l_end;
                            cut_at_eof = true;
                            done_scan = true;
                        } else {
                            need_wider = true;
                        }
                        break;
                    }
                    let next_end = raw_line_end(&window, l_end);
                    if !ends_with_break(&window[l_end..next_end]) && !win_at_eof {
                        need_wider = true;
                        break;
                    }
                    if is_blank_slice(&window[l_end..next_end]) {
                        if next_end == window.len() && win_at_eof {
                            state = tok.push((l_end, 0), (next_end, 0), state);
                            lines_fed += 1;
                            cut_rel = next_end;
                            cut_at_eof = true;
                            done_scan = true;
                            break;
                        }
                        state = tok.push((l_end, 0), (next_end, 0), state);
                        lines_fed += 1;
                        if state == State::Next(StateName::Document(document::Step::FlowEnd)) {
                            state = document::settle_line_end(&mut tok);
                        }
                        l_end = next_end;
                        continue;
                    }
                    if !win_at_eof && lines_available(&window, l_end) < 3 {
                        need_wider = true;
                        break;
                    }
                    if can_cut_before(&tok, &window, l_end, profile, switches) {
                        cut_rel = l_end;
                        cut_at_eof = false;
                        done_scan = true;
                    } else {
                        cur = l_end;
                    }
                    break;
                }
                if need_wider || done_scan {
                    break;
                }
                continue;
            }

            cur = l_end;
        }

        if need_wider {
            let doubled = if win_aim <= doc_len / 2 {
                win_aim * 2
            } else {
                doc_len
            };
            win_aim = doubled.max(window.len() + INIT_WIN_BYTES);
            continue;
        }

        let child_failed = tok.document.child.as_ref().map_or(0, |c| c.failed_bytes);
        let tok_failed = tok.failed_bytes + child_failed;

        if cut_at_eof {
            let _ = tok.flush(state, true);
        } else {
            let _ = document::finish_cut_tile(&mut tok);
        }

        let max_seen = parse_state.max_seen.get();
        let mut events = tok.events;

        // Settle heading/callout trailing attributes and string subtokens on `&window[..cut_rel]`.
        let tile_slice = &window[..cut_rel];
        let tile_ps = ParseState {
            bytes: tile_slice,
            definitions: Definitions::default(),
            profile: Some(profile),
            lookup: None,
            max_seen: Cell::new(0),
            lookup_calls: Cell::new(0),
        };
        heading::settle(&mut events, &tile_ps);
        loop {
            let sub = subtokenize(&mut events, &tile_ps, Some(&Content::String));
            if sub.done {
                break;
            }
        }

        counters.scanned_bytes += cut_rel;
        counters.failed_probe_bytes += tok_failed;
        counters.block_lines += lines_fed;

        let defs = extract_defs(&events, tile_slice);
        let raw_hosts = extract_raw_hosts(&events);
        let read_ahead_bytes = max_seen.saturating_sub(cut_rel);

        return RawTile {
            tile_bytes: cut_rel,
            read_ahead_bytes,
            entry_state,
            built_at_eof: cut_at_eof,
            block_events: Arc::new(events),
            raw_hosts,
            defs,
        };
    }
}

fn can_cut_before(
    tok: &Tokenizer,
    window: &[u8],
    next_start: usize,
    profile: &DialectProfile,
    switches: FaultSwitch,
) -> bool {
    if tok.document.closer.is_some() || tok.document.open {
        return false;
    }
    let Some(child) = tok.document.child.as_ref() else {
        return false;
    };
    if child.term.is_some() || child.interrupt {
        return false;
    }
    if child.concrete && !switches.weak_fence_check {
        return false;
    }
    if switches.weak_fence_check && child.stack.as_slice() == [Name::CodeFenced] {
        return tok.document.stack.is_empty();
    }
    if !child.stack.is_empty() {
        if child.stack.as_slice() == [Name::CodeIndented] && tok.document.stack.is_empty() {
            let (indent_cols, _) = line_indent_and_first(window, next_start);
            return indent_cols < 4;
        }
        return false;
    }

    let (indent_cols, first_b) = line_indent_and_first(window, next_start);
    if tok.document.stack.is_empty() {
        if tok.events.iter().any(|e| e.name == Name::ListItem)
            && indent_cols <= 3
            && matches!(first_b, Some(b'*' | b'+' | b'-' | b'0'..=b'9'))
        {
            return false;
        }
        if profile.has(Feature::DefinitionLists)
            && (child_has_event(child, Name::DefinitionTerm)
                || tok.events.iter().any(|e| e.name == Name::DefinitionBody))
            && (crate::construct::definition_body::marks(window, next_start)
                || crate::construct::definition_term::near(window, next_start))
        {
            return false;
        }
        if profile.has(Feature::BlockIdentifiers)
            && tok_ends_anchorable(tok, child)
            && starts_like_block_id(window, next_start)
        {
            return false;
        }
        return true;
    }
    match tok.document.stack[0].kind {
        Container::FootnoteDefinition => indent_cols < 4,
        Container::DefinitionBody => {
            indent_cols < tok.document.stack[0].size
                && !crate::construct::definition_body::marks(window, next_start)
                && !(profile.has(Feature::DefinitionLists)
                    && crate::construct::definition_term::near(window, next_start))
        }
        Container::ListItem => {
            indent_cols < tok.document.stack[0].size
                && !matches!(first_b, Some(b'*' | b'+' | b'-' | b'0'..=b'9'))
                && !(profile.has(Feature::BlockIdentifiers)
                    && starts_like_block_id(window, next_start))
        }
        Container::BlockQuote | Container::Directive => false,
    }
}

fn child_has_event(child: &Tokenizer, wanted: Name) -> bool {
    child.events.iter().any(|e| e.name == wanted)
}

fn tok_ends_anchorable(tok: &Tokenizer, child: &Tokenizer) -> bool {
    tok.events
        .iter()
        .any(|e| matches!(e.name, Name::BlockQuote | Name::ListItem))
        || child.events.iter().any(|e| e.name == Name::TableHead)
}

fn last_top_block_name(events: &[Event]) -> Option<Name> {
    let mut depth = 0usize;
    let mut last = None;
    for ev in events {
        if ev.kind == EventKind::Enter {
            if depth == 0 && matches!(ev.name.role(), crate::event::Role::Block(_)) {
                last = Some(ev.name);
            }
            depth += 1;
        } else {
            depth = depth.saturating_sub(1);
        }
    }
    last
}

struct HostEnv<'a> {
    tile_bytes: &'a [u8],
    block_events: &'a [Event],
    profile: &'a DialectProfile,
    relations: &'a RelationIndex,
}

/// Run `InlineLevel` (`Content::Text` / `Content::Cell` + nested sublinks) on a single host.
fn run_inline_host(
    env: &HostEnv<'_>,
    head_event_idx: usize,
    in_table_cell: bool,
    rel_pieces: &[Bounds],
    counters: &mut Counters,
) -> Arc<InlineData> {
    let ps = ParseState {
        bytes: env.tile_bytes,
        definitions: Definitions::default(),
        profile: Some(env.profile),
        lookup: Some(env.relations),
        max_seen: Cell::new(0),
        lookup_calls: Cell::new(0),
    };

    let head = &env.block_events[head_event_idx];
    let mut tok = Tokenizer::new(head.point.clone(), &ps);
    tok.cell = in_table_cell;
    let init_state = State::Next(StateName::Text(text::Step::Before));
    let end_state = feed(&mut tok, env.block_events, head_event_idx, init_state);
    let _ = tok.flush(end_state, true);

    let mut sub_events = tok.events;
    let mut probed_defs = tok.probed_defs;
    let mut custom_tokens = tok.custom_tokens;
    let mut failed_bytes = tok.failed_bytes;

    // Resolve any nested sublinks (e.g. ResourceDestinationText, ResourceTitleText, DirectiveLabelText).
    resolve_nested_links(
        &mut sub_events,
        &ps,
        &mut probed_defs,
        &mut custom_tokens,
        &mut failed_bytes,
    );

    let host_bytes: usize = rel_pieces.iter().map(|b| b.end - b.start).sum();
    counters.inline_hosts += 1;
    counters.created_inlines += 1;
    counters.inline_bytes += host_bytes;
    counters.failed_probe_bytes += failed_bytes;
    counters.ref_lookups += ps.lookup_calls.get();

    Arc::new(InlineData {
        sub_events,
        custom_tokens,
        probed_defs,
    })
}

fn resolve_nested_links(
    events: &mut Vec<Event>,
    ps: &ParseState,
    probed_defs: &mut Vec<DefKey>,
    custom_tokens: &mut Vec<(usize, usize, String, bool)>,
    failed_bytes: &mut usize,
) {
    loop {
        let mut map = EditMap::new();
        let mut done = true;
        let mut acc = (0usize, 0usize);
        let mut idx = 0usize;

        while idx < events.len() {
            if let Some(ref link) = events[idx].link {
                if link.previous.is_none() {
                    let mut sub_tok = Tokenizer::new(events[idx].point.clone(), ps);
                    sub_tok.cell = link.content == Content::Cell;
                    let init = State::Next(match link.content {
                        Content::Content => StateName::Content(content::Step::DefinitionBefore),
                        Content::String => StateName::String(string::Step::Start),
                        _ => StateName::Text(text::Step::Before),
                    });
                    let end_st = feed(&mut sub_tok, events, idx, init);
                    let _ = sub_tok.flush(end_st, true);
                    for k in sub_tok.probed_defs {
                        if !probed_defs.contains(&k) {
                            probed_defs.push(k);
                        }
                    }
                    custom_tokens.extend(sub_tok.custom_tokens);
                    *failed_bytes += sub_tok.failed_bytes;
                    done = false;
                    acc = divide_events(&mut map, events, idx, &mut sub_tok.events, acc);
                }
            }
            idx += 1;
        }

        map.consume(events);
        if done {
            break;
        }
    }
}

fn compile_block_record(
    block_events: &[Event],
    hosts: &[InlineHostSlot],
    tile_bytes: &[u8],
    at_doc_end: bool,
    profile: &DialectProfile,
) -> (Option<Node>, Vec<Node>) {
    if hosts.is_empty() {
        return compile_tile(block_events, tile_bytes, at_doc_end, &[], Some(profile));
    }

    let mut expanded = block_events.to_vec();
    let mut map = EditMap::new();
    let mut acc = (0usize, 0usize);
    let mut custom_tokens = Vec::new();

    for slot in hosts {
        let mut child_evs = slot.data.sub_events.clone();
        acc = divide_events(
            &mut map,
            &expanded,
            slot.head_event_idx,
            &mut child_evs,
            acc,
        );
        if !slot.data.custom_tokens.is_empty() {
            custom_tokens.extend_from_slice(&slot.data.custom_tokens);
        }
    }
    map.consume(&mut expanded);
    compile_tile(
        &expanded,
        tile_bytes,
        at_doc_end,
        &custom_tokens,
        Some(profile),
    )
}

fn inspect_nodes(nodes: &[Node], block_events: &[Event], tile_bytes: &[u8]) -> (CombineKind, bool) {
    let mut uses_blank_tail = block_events.iter().any(|e| {
        matches!(
            e.name,
            Name::ThematicBreak
                | Name::FootnoteDefinition
                | Name::CodeIndented
                | Name::ListOrdered
                | Name::ListUnordered
                | Name::BlockQuote
        )
    });

    let Some(last) = nodes.last() else {
        return (CombineKind::Plain, uses_blank_tail);
    };
    let unanchored = last.anchor.is_none();
    let combine = match &last.kind {
        Kind::List { delimiter, .. } => {
            uses_blank_tail = true;
            let marker =
                find_last_list_marker(block_events, tile_bytes).unwrap_or(match delimiter {
                    Some(crate::ast::Delimiter::Parenthesis) => b')',
                    Some(crate::ast::Delimiter::Period) => b'.',
                    None => b'-',
                });
            CombineKind::List { marker, unanchored }
        }
        Kind::DefinitionList { .. } => CombineKind::DefList,
        Kind::Callout { .. } | Kind::Table { .. } if unanchored => CombineKind::Anchorable,
        _ => CombineKind::Plain,
    };
    (combine, uses_blank_tail)
}

fn find_last_list_marker(events: &[Event], tile_bytes: &[u8]) -> Option<u8> {
    let mut found = None;
    for ev in events {
        if ev.kind == EventKind::Exit && ev.name == Name::ListItemMarker && ev.point.index > 0 {
            if let Some(&b) = tile_bytes.get(ev.point.index - 1) {
                found = Some(b);
            }
        }
    }
    found
}

fn extract_raw_hosts(events: &[Event]) -> Vec<RawHost> {
    let mut out = Vec::new();
    for (idx, ev) in events.iter().enumerate() {
        if ev.kind == EventKind::Enter {
            if let Some(ref lnk) = ev.link {
                if lnk.previous.is_none() && matches!(lnk.content, Content::Text | Content::Cell) {
                    let mut rel_pieces = Vec::new();
                    let mut cur = Some(idx);
                    while let Some(c) = cur {
                        let s = events[c].point.index;
                        let e = events[c + 1].point.index;
                        rel_pieces.push(Bounds::new(s, e));
                        cur = events[c].link.as_ref().and_then(|l| l.next);
                    }
                    out.push(RawHost {
                        head_event_idx: idx,
                        in_table_cell: lnk.content == Content::Cell,
                        rel_pieces,
                    });
                }
            }
        }
    }
    out
}

fn extract_defs(events: &[Event], bytes: &[u8]) -> Vec<DefRecord> {
    let has_def = events.iter().any(|e| {
        e.kind == EventKind::Enter && matches!(e.name, Name::Definition | Name::FootnoteDefinition)
    });
    if !has_def {
        return Vec::new();
    }

    // Build exits table once to extract decoded destination/title/label cleanly.
    let mut exits = vec![0usize; events.len()];
    let mut stack = Vec::new();
    for (i, ev) in events.iter().enumerate() {
        if ev.kind == EventKind::Enter {
            stack.push(i);
        } else if let Some(en) = stack.pop() {
            exits[en] = i;
        }
    }

    let mut out = Vec::new();
    let mut ord = 0u32;
    let mut idx = 0usize;
    while idx < events.len() {
        if events[idx].kind == EventKind::Enter {
            if events[idx].name == Name::Definition {
                let end = exits[idx];
                if let Some(rec) = decode_link_def(events, &exits, bytes, idx, end, ord) {
                    out.push(rec);
                    ord += 1;
                }
            } else if events[idx].name == Name::FootnoteDefinition {
                let end = exits[idx];
                if let Some(rec) = decode_note_def(events, &exits, bytes, idx, end, ord) {
                    out.push(rec);
                    ord += 1;
                }
            }
        }
        idx += 1;
    }
    out
}

fn decode_link_def(
    events: &[Event],
    exits: &[usize],
    bytes: &[u8],
    enter: usize,
    exit: usize,
    local_ord: u32,
) -> Option<DefRecord> {
    let (_, nodes) = compile_tile(&events[enter..=exit], bytes, false, &[], None);
    for n in &nodes {
        if let Kind::Reference {
            label: lbl,
            dest: Destination::Url(url),
            title,
        } = &n.kind
        {
            let _ = exits;
            return Some(DefRecord {
                local_ord,
                key: DefKey::LinkRef(lbl.clone()),
                destination: url.clone(),
                title: title.clone(),
            });
        }
    }
    None
}

fn decode_note_def(
    events: &[Event],
    exits: &[usize],
    bytes: &[u8],
    enter: usize,
    exit: usize,
    local_ord: u32,
) -> Option<DefRecord> {
    let mut i = enter + 1;
    while i < exit {
        if events[i].kind == EventKind::Enter && events[i].name == Name::FootnoteDefinitionLabelText
        {
            let norm = normalize_label(&label(bytes, events, i, exits[i]));
            return Some(DefRecord {
                local_ord,
                key: DefKey::Footnote(norm),
                destination: String::new(),
                title: None,
            });
        }
        i += 1;
    }
    None
}

fn compute_doc_span_end(store: &TextStore) -> usize {
    let len = store.len_bytes();
    if len == 0 {
        return 0;
    }
    let tail_start = len.saturating_sub(4);
    let mut tail = Vec::with_capacity(4);
    store.read_into(Bounds::new(tail_start, len), &mut tail);
    tail_start + line_start_before_end(&tail)
}

fn raw_line_end(bytes: &[u8], from: usize) -> usize {
    let mut idx = from;
    while idx < bytes.len() {
        let b = bytes[idx];
        if b == b'\n' {
            return idx + 1;
        }
        if b == b'\r' {
            if idx + 1 < bytes.len() && bytes[idx + 1] == b'\n' {
                return idx + 2;
            }
            return idx + 1;
        }
        idx += 1;
    }
    bytes.len()
}

fn ends_with_break(line: &[u8]) -> bool {
    matches!(line.last(), Some(b'\n' | b'\r'))
}

fn is_blank_slice(line: &[u8]) -> bool {
    line.iter()
        .all(|b| matches!(b, b' ' | b'\t' | b'\r' | b'\n'))
}

fn lines_available(bytes: &[u8], from: usize) -> usize {
    let mut count = 0usize;
    let mut cur = from;
    while cur < bytes.len() && count < 3 {
        let next = raw_line_end(bytes, cur);
        if !ends_with_break(&bytes[cur..next]) {
            break;
        }
        count += 1;
        cur = next;
    }
    count
}

fn line_indent_and_first(bytes: &[u8], from: usize) -> (usize, Option<u8>) {
    let mut cols = 0usize;
    let mut idx = from;
    while idx < bytes.len() {
        match bytes[idx] {
            b' ' => {
                cols += 1;
                idx += 1;
            }
            b'\t' => {
                cols += 4 - (cols % 4);
                idx += 1;
            }
            b'\r' | b'\n' => return (cols, None),
            other => return (cols, Some(other)),
        }
    }
    (cols, None)
}

fn starts_like_block_id(bytes: &[u8], from: usize) -> bool {
    let (cols, first_b) = line_indent_and_first(bytes, from);
    cols <= 3 && first_b == Some(b'#')
}
