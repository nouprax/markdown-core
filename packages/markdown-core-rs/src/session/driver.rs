//! Incremental transaction driver (`ParseDriver`), windowed `BlockLevel` scanner,
//! `InlineLevel` segmented host runner, and `BlockTree` / `RelationIndex` coordinator.

use crate::ast::{Bounds, Destination, Flow, Kind, Node};
use crate::construct::{content, document, heading, string, text};
use crate::event::{Content, Event, Kind as EventKind, Name, Point};
use crate::parser::ParseState;
use crate::session::index::{DefKey, DefLookup, DefRecord, OrderKey, RelationIndex};
use crate::session::profile::{DialectProfile, Feature};
use crate::session::text::{PositionMap, TextStore};
use crate::session::tree::{
    AstAssembler, BlockPiece, BlockRecord, BlockStats, BlockTree, CheckpointState, ContainerFrame,
    InlineData, InlineHostSlot, OpenHead, TileItem, TileNode,
};
use crate::session::{Counters, EditDiff, FallbackReason, HostId, OwnerId, Revision, Side};
use crate::state::{Name as StateName, State};
use crate::subtokenize::{divide_events, feed, subtokenize};
use crate::to_ast::{compile_tile, compile_tile_items, line_start_before_end, TileCompileInput};
use crate::tokenizer::{Container, ContainerState, Definitions, FlowState, Resume, Tokenizer};
use crate::util::classes::normalize_label;
use crate::util::edit_map::EditMap;
use crate::util::skip;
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

/// Monotonic ID allocator owned by [`crate::session::Session`].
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
    exit_state: CheckpointState,
    pre_cut_containers: Arc<[ContainerFrame]>,
    kept_depth: usize,
    ended_with_blank: bool,
    tail_blank_quotes: Option<u16>,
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
    let mut relations = RelationIndex::default();
    let doc_span_end = compute_doc_span_end(&text);
    rebuild_all_on_text(text, doc_span_end, profile, &mut relations, ids, switches)
}

/// Stream a one-shot canonical AST parse through [`AstAssembler`] without retaining persistent
/// [`BlockTree`] nodes, per-tile [`Event`] buffers, or reverse [`RelationIndex`] host shards.
pub(crate) fn parse_oneshot_with_profile(source: &str, profile: &DialectProfile) -> Node {
    let text = TextStore::from_text(source);
    let doc_span_end = compute_doc_span_end(&text);
    let doc_len = text.len_bytes();
    if doc_len == 0 {
        return AstAssembler::new(0).finish(doc_span_end).0;
    }

    let mut counters = Counters::default();
    let switches = FaultSwitch::default();
    let mut raw_tiles = Vec::new();
    let mut pos = 0usize;
    let mut cur_cp = CheckpointState::doc_start(profile.id());
    let mut has_defs = false;
    while pos < doc_len {
        let raw = scan_tile_at(&text, profile, pos, cur_cp, switches, &mut counters);
        cur_cp = raw.exit_state.clone();
        cur_cp.at_doc_start = false;
        pos += raw.tile_bytes;
        has_defs |= !raw.defs.is_empty();
        raw_tiles.push(raw);
    }

    let mut relations = RelationIndex::default();
    if has_defs {
        let ord_list = OrderKey::between(None, None, raw_tiles.len());
        let mut added_defs = Vec::new();
        for (idx, (raw, ord_key)) in raw_tiles.iter().zip(ord_list).enumerate() {
            if !raw.defs.is_empty() {
                added_defs.push((OwnerId((idx as u64) + 1), ord_key, raw.defs.clone()));
            }
        }
        let _ = relations.update_batch(&[], &added_defs);
    }

    let mut asm = AstAssembler::new(raw_tiles.len());
    let mut cur_byte = 0usize;
    let mut tile_buf = Vec::new();
    let mut next_host = 1u64;
    for raw in raw_tiles {
        tile_buf.clear();
        text.read_into(
            Bounds::new(cur_byte, cur_byte + raw.tile_bytes),
            &mut tile_buf,
        );
        let at_doc_end = cur_byte + raw.tile_bytes == doc_len;

        let mut hosts = Vec::with_capacity(raw.raw_hosts.len());
        for rh in raw.raw_hosts {
            let host_id = HostId(next_host);
            next_host += 1;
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
            hosts.push(InlineHostSlot {
                host_id,
                head_event_idx: rh.head_event_idx,
                in_table_cell: rh.in_table_cell,
                rel_pieces: rh.rel_pieces,
                data,
            });
        }

        let (rel_metadata, rel_items) = compile_block_record(
            &raw.block_events,
            &hosts,
            &tile_buf,
            at_doc_end,
            profile,
            (&raw.entry_state, raw.kept_depth, &raw.exit_state),
        );
        asm.feed_tile(
            raw.tile_bytes,
            raw.tail_blank_quotes,
            rel_metadata.as_ref(),
            &rel_items,
        );
        cur_byte += raw.tile_bytes;
    }
    drop(tile_buf);
    drop(relations);
    drop(text);
    asm.finish(doc_span_end).0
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

struct PriorListProbe {
    mapped_probe_byte: usize,
    list_depth: usize,
    old_tight: bool,
}

struct SplicedTableProbe {
    reused_row_start: usize,
    old_head_owner: OwnerId,
    old_cols: Vec<Flow>,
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
        return (rebuilt, diff, counters);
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
    let windows = build_rescan_windows(prior, &new_text, &pos_map, new_profile, &mut counters);

    let mut prior_lists: Vec<PriorListProbe> = Vec::with_capacity(windows.len() * 4);
    let mut spliced_tables: Vec<SplicedTableProbe> = Vec::new();
    let mut code_probe_bytes: Vec<usize> = Vec::new();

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

        let mut cur_cp = if old_idx == 0 {
            CheckpointState::doc_start(new_profile.id())
        } else {
            let (_, prev_rec) = prior.tree.tile_at(old_idx - 1).expect("predecessor tile");
            let mut st = prev_rec.exit_state.clone();
            st.at_doc_start = cur_new_pos == 0;
            st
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
                    shifted_start == cur_new_pos
                        && o_rec.entry_state == cur_cp
                        && !(o_rec.built_at_eof && cur_new_pos + o_rec.tile_bytes < new_len)
                };

            if can_splice {
                break;
            }

            let raw = scan_tile_at(
                &new_text,
                new_profile,
                cur_new_pos,
                cur_cp,
                switches,
                &mut counters,
            );
            cur_cp = raw.exit_state.clone();
            cur_cp.at_doc_start = false;
            let start_at = cur_new_pos;
            cur_new_pos += raw.tile_bytes;
            raw_scanned_in_win.push((start_at, raw));
        }

        // Trim untouched identical leading/trailing tiles from the rescan window so `EditDiff`
        // reports only the genuinely changed interior owners!
        let mut lead_reused: Vec<Arc<BlockRecord>> = Vec::new();
        let mut tail_reused: Vec<Arc<BlockRecord>> = Vec::new();
        if !switches.no_reuse {
            while !old_removed_in_win.is_empty() && !raw_scanned_in_win.is_empty() {
                let (o_start, ref o_rec) = old_removed_in_win[0];
                let (t_start, ref raw) = raw_scanned_in_win[0];
                if is_identical_reused_tile(&pos_map, o_start, o_rec, t_start, raw) {
                    let (_, kept_rec) = old_removed_in_win.remove(0);
                    raw_scanned_in_win.remove(0);
                    counters.reused_blocks += 1;
                    lead_reused.push(kept_rec);
                } else {
                    break;
                }
            }

            while !old_removed_in_win.is_empty() && !raw_scanned_in_win.is_empty() {
                let (o_start, ref o_rec) = *old_removed_in_win.last().expect("non-vacant");
                let (t_start, ref raw) = *raw_scanned_in_win.last().expect("non-vacant");
                if is_identical_reused_tile(&pos_map, o_start, o_rec, t_start, raw) {
                    let (_, kept_rec) = old_removed_in_win.pop().expect("pop old");
                    raw_scanned_in_win.pop().expect("pop raw");
                    counters.reused_blocks += 1;
                    tail_reused.push(kept_rec);
                } else {
                    break;
                }
            }
            tail_reused.reverse();
        }

        let lead_count = lead_reused.len();
        if !lead_reused.is_empty() {
            pieces.push(Arc::new(BlockPiece::Records(lead_reused)));
        }

        let tail_size: usize = tail_reused.iter().map(|r| r.tile_bytes).sum();
        let after_new_start = cur_new_pos - tail_size;
        let scanned_size: usize = raw_scanned_in_win.iter().map(|(_, r)| r.tile_bytes).sum();
        let delta_new_start = after_new_start - scanned_size;
        let after_old_idx = old_idx - tail_reused.len();
        let has_delta = !old_removed_in_win.is_empty() || !raw_scanned_in_win.is_empty();

        if has_delta {
            if let Some(before_old_idx) = (win_start + lead_count).checked_sub(1) {
                let (_, before_rec) = prior.tree.tile_at(before_old_idx).expect("valid before");
                if delta_new_start > 0 {
                    if matches!(before_rec.exit_state.flow, FlowState::Fence(_)) {
                        code_probe_bytes.push(delta_new_start - 1);
                    }
                    for probe_d in collect_tile_list_depths(before_rec) {
                        if let Some(old_ls) = prior.tree.list_span_at_depth(before_old_idx, probe_d)
                        {
                            prior_lists.push(PriorListProbe {
                                mapped_probe_byte: delta_new_start - 1,
                                list_depth: probe_d,
                                old_tight: old_ls.tight,
                            });
                        }
                    }
                }
            }

            if !old_removed_in_win.is_empty() {
                let old_probe_idx = win_start + lead_count;
                let (_, probe_rec) = prior.tree.tile_at(old_probe_idx).expect("valid probe");
                for probe_d in collect_tile_list_depths(probe_rec) {
                    if let Some(old_ls) = prior.tree.list_span_at_depth(old_probe_idx, probe_d) {
                        let mapped = pos_map.old_to_new(old_ls.span.start, Side::Right);
                        prior_lists.push(PriorListProbe {
                            mapped_probe_byte: mapped,
                            list_depth: probe_d,
                            old_tight: old_ls.tight,
                        });
                    }
                }
            }

            if after_old_idx < old_tile_count {
                let (_, after_rec) = prior.tree.tile_at(after_old_idx).expect("valid after tile");
                if matches!(after_rec.entry_state.flow, FlowState::Fence(_)) {
                    code_probe_bytes.push(after_new_start);
                }
                if matches!(after_rec.entry_state.flow, FlowState::Table { .. }) {
                    if let Some((_, old_head_owner, old_cols)) =
                        prior.tree.table_head_at(after_old_idx)
                    {
                        spliced_tables.push(SplicedTableProbe {
                            reused_row_start: after_new_start,
                            old_head_owner,
                            old_cols: old_cols.to_vec(),
                        });
                    }
                }
                for probe_d in collect_tile_list_depths(after_rec) {
                    if let Some(old_ls) = prior.tree.list_span_at_depth(after_old_idx, probe_d) {
                        prior_lists.push(PriorListProbe {
                            mapped_probe_byte: after_new_start,
                            list_depth: probe_d,
                            old_tight: old_ls.tight,
                        });
                    }
                }
            }
        }

        let left_key = last_piece_order_key(&pieces).or_else(|| {
            if win_start > 0 {
                prior
                    .tree
                    .tile_at(win_start - 1)
                    .map(|(_, r)| r.order_key.clone())
            } else {
                None
            }
        });

        let right_key = tail_reused
            .first()
            .map(|r| r.order_key.clone())
            .or_else(|| {
                if old_idx < old_tile_count {
                    prior
                        .tree
                        .tile_at(old_idx)
                        .map(|(_, r)| r.order_key.clone())
                } else {
                    None
                }
            });

        let new_ord_list = OrderKey::between(
            left_key.as_ref(),
            right_key.as_ref(),
            raw_scanned_in_win.len(),
        );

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

        if !tail_reused.is_empty() {
            pieces.push(Arc::new(BlockPiece::Records(tail_reused)));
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
        for (batch_idx, pt) in batch.into_iter().enumerate() {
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
                            relations.record_host_probes(
                                prior_slot.host_id,
                                pt.order_key.clone(),
                                stored,
                            );
                            prior_slot.data = data;
                        } else if !prior_slot.data.probed_defs.is_empty() {
                            relations.update_host_order(prior_slot.host_id, &pt.order_key);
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
                        relations.record_host_probes(host_id, pt.order_key.clone(), stored);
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

            let (rel_metadata, rel_items) = compile_block_record(
                &pt.raw.block_events,
                &hosts,
                &tile_buf,
                at_doc_end,
                new_profile,
                (&pt.raw.entry_state, pt.raw.kept_depth, &pt.raw.exit_state),
            );
            let cached_stats = BlockStats::from_tile(
                pt.raw.tile_bytes,
                pt.raw.read_ahead_bytes,
                &pt.raw.entry_state,
                &pt.raw.exit_state,
                pt.raw.kept_depth,
                pt.raw.tail_blank_quotes,
                &rel_items,
            );
            counters.created_blocks += 1;

            if (batch_idx == 0 && matches!(pt.raw.entry_state.flow, FlowState::Fence(_)))
                || (!matches!(pt.raw.entry_state.flow, FlowState::Fence(_))
                    && matches!(pt.raw.exit_state.flow, FlowState::Fence(_)))
            {
                code_probe_bytes.push(pt.new_start);
            }

            built_recs.push(Arc::new(BlockRecord {
                owner_id: pt.owner_id,
                order_key: pt.order_key,
                tile_bytes: pt.raw.tile_bytes,
                read_ahead_bytes: pt.raw.read_ahead_bytes,
                entry_state: pt.raw.entry_state,
                exit_state: pt.raw.exit_state,
                pre_cut_containers: pt.raw.pre_cut_containers,
                kept_depth: pt.raw.kept_depth,
                ended_with_blank: pt.raw.ended_with_blank,
                tail_blank_quotes: pt.raw.tail_blank_quotes,
                built_at_eof: pt.raw.built_at_eof,
                defs: pt.raw.defs,
                block_events: pt.raw.block_events,
                hosts,
                rel_metadata: rel_metadata.map(Arc::new),
                rel_items: Arc::new(rel_items),
                cached_stats,
            }));
        }
        pieces[piece_idx] = Arc::new(BlockPiece::Records(built_recs));
    }

    let mut tree = BlockTree::assemble(pieces);

    // Handle remote hosts residing in untouched BlockTree tiles in `O(k log B)` via `OrderKey`!
    let left_presence: BTreeSet<HostId> = outcome
        .presence_hosts
        .difference(&handled_remote)
        .copied()
        .collect();
    let all_remote_interest: BTreeSet<HostId> =
        left_presence.union(&outcome.value_hosts).copied().collect();

    let mut semantic_owners = Vec::new();
    if !all_remote_interest.is_empty() {
        let mut aim_orders: BTreeSet<OrderKey> = BTreeSet::new();
        for &hid in &all_remote_interest {
            if let Some(ord_key) = relations.host_order_key(hid) {
                aim_orders.insert(ord_key.clone());
            }
        }
        let mut updates: Vec<(usize, Arc<BlockRecord>)> = Vec::new();
        for ord_key in aim_orders {
            let Some((tile_idx, t_start, rec)) = tree.tile_at_order_key(&ord_key) else {
                continue;
            };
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
                    relations.record_host_probes(h.host_id, rec.order_key.clone(), stored);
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

            let (rel_metadata, rel_items) = compile_block_record(
                &rec.block_events,
                &new_hosts,
                &tile_buf,
                at_doc_end,
                new_profile,
                (&rec.entry_state, rec.kept_depth, &rec.exit_state),
            );
            let cached_stats = BlockStats::from_tile(
                rec.tile_bytes,
                rec.read_ahead_bytes,
                &rec.entry_state,
                &rec.exit_state,
                rec.kept_depth,
                rec.tail_blank_quotes,
                &rel_items,
            );
            let mut fresh_rec = (**rec).clone();
            fresh_rec.hosts = new_hosts;
            fresh_rec.rel_metadata = rel_metadata.map(Arc::new);
            fresh_rec.rel_items = Arc::new(rel_items);
            fresh_rec.cached_stats = cached_stats;
            updates.push((tile_idx, Arc::new(fresh_rec)));
        }

        for (tile_idx, next_rec) in updates {
            tree = tree.replace_tile(tile_idx, &next_rec);
        }
    }

    let emitted_spans = build_emitted_new_spans(&replaced_owners, &inserted_owners);

    // Check if any surviving `List` flipped its `tight` property in O(log B)!
    for pl in &prior_lists {
        if let Some((new_t_idx, _, _)) = tree.tile_at_byte(pl.mapped_probe_byte) {
            if let Some(new_ls) = tree.list_span_at_depth(new_t_idx, pl.list_depth) {
                if new_ls.tight != pl.old_tight
                    && !span_covered(&emitted_spans, new_ls.span)
                    && !semantic_owners
                        .iter()
                        .any(|&(oid, sp)| oid == new_ls.head_owner && sp == new_ls.span)
                {
                    semantic_owners.push((new_ls.head_owner, new_ls.span));
                }
            }
        }
    }

    // Report surviving `Table` owners whose column alignments or head owner changed on reused rows!
    for sp in &spliced_tables {
        if let Some((row_idx, _, _)) = tree.tile_at_byte(sp.reused_row_start) {
            if let Some((new_head, new_owner, new_cols)) = tree.table_head_at(row_idx) {
                if new_cols != sp.old_cols.as_slice() || new_owner != sp.old_head_owner {
                    if let Some((head_owner, _, _, t_span)) = tree.outer_table_span(new_head) {
                        if !span_covered(&emitted_spans, t_span)
                            && !semantic_owners
                                .iter()
                                .any(|&(oid, b)| oid == head_owner && b == t_span)
                        {
                            semantic_owners.push((head_owner, t_span));
                        }
                    }
                }
            }
        }
    }

    // Report surviving `CodeFenced` owners whose interior, deleted, or border lines changed!
    for c_byte in code_probe_bytes {
        if let Some((new_t_idx, _, _)) = tree.tile_at_byte(c_byte) {
            if let Some((head_owner, _, _, c_span)) = tree.outer_code_span(new_t_idx) {
                if !span_covered(&emitted_spans, c_span)
                    && !semantic_owners
                        .iter()
                        .any(|&(oid, sp)| oid == head_owner && sp == c_span)
                {
                    semantic_owners.push((head_owner, c_span));
                }
            }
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

fn collect_tile_list_depths(rec: &BlockRecord) -> Vec<usize> {
    let mut out = Vec::new();
    for (d, frame) in rec.entry_state.containers.iter().enumerate() {
        if frame.kind == Container::ListItem {
            out.push(d);
        }
    }
    let mut cur_d = rec.entry_state.containers.len();
    for item in rec.rel_items.iter() {
        match item {
            TileItem::Open(OpenHead::ListItem { .. }) => {
                if !out.contains(&cur_d) {
                    out.push(cur_d);
                }
                cur_d += 1;
            }
            TileItem::Open(_) => cur_d += 1,
            TileItem::Close(_) => cur_d = cur_d.saturating_sub(1),
            TileItem::Node(TileNode::ListItem { .. }) => {
                if !out.contains(&cur_d) {
                    out.push(cur_d);
                }
            }
            TileItem::Node(_) | TileItem::ItemStep { .. } => {}
        }
    }
    out
}

fn build_emitted_new_spans(
    replaced_owners: &[(OwnerId, Bounds, Bounds)],
    inserted_owners: &[(OwnerId, Bounds)],
) -> Vec<Bounds> {
    let mut raw: Vec<Bounds> = Vec::with_capacity(replaced_owners.len() + inserted_owners.len());
    for &(_, _, nb) in replaced_owners {
        raw.push(nb);
    }
    for &(_, nb) in inserted_owners {
        raw.push(nb);
    }
    raw.sort_unstable_by(|a, b| a.start.cmp(&b.start).then_with(|| a.end.cmp(&b.end)));
    let mut fused: Vec<Bounds> = Vec::with_capacity(raw.len());
    for sp in raw {
        if let Some(last) = fused.last_mut() {
            if sp.start <= last.end {
                last.end = last.end.max(sp.end);
                continue;
            }
        }
        fused.push(sp);
    }
    fused
}

fn span_covered(emitted: &[Bounds], aim: Bounds) -> bool {
    let idx = emitted.partition_point(|b| b.start <= aim.start);
    idx > 0 && emitted[idx - 1].end >= aim.end
}

fn is_identical_reused_tile(
    pos_map: &PositionMap,
    o_start: usize,
    o_rec: &BlockRecord,
    t_start: usize,
    raw: &RawTile,
) -> bool {
    let old_bounds = Bounds::new(o_start, o_start + o_rec.tile_bytes);
    !old_bounds_touched(pos_map, old_bounds)
        && pos_map.old_to_new(o_start, Side::Right) == t_start
        && raw.tile_bytes == o_rec.tile_bytes
        && raw.entry_state == o_rec.entry_state
        && raw.exit_state == o_rec.exit_state
        && raw.kept_depth == o_rec.kept_depth
        && raw.built_at_eof == o_rec.built_at_eof
        && events_equal(&raw.block_events, &o_rec.block_events)
}

fn events_equal(left: &[Event], right: &[Event]) -> bool {
    if left.len() != right.len() {
        return false;
    }
    for (a, b) in left.iter().zip(right) {
        if a.kind != b.kind
            || a.name != b.name
            || a.point.line != b.point.line
            || a.point.column != b.point.column
            || a.point.index != b.point.index
            || a.point.vs != b.point.vs
        {
            return false;
        }
        match (&a.link, &b.link) {
            (None, None) => {}
            (Some(la), Some(lb)) => {
                if la.previous != lb.previous || la.next != lb.next || la.content != lb.content {
                    return false;
                }
            }
            _ => return false,
        }
    }
    true
}

fn last_piece_order_key(pieces: &[Arc<BlockPiece>]) -> Option<OrderKey> {
    for piece in pieces.iter().rev() {
        match piece.as_ref() {
            BlockPiece::Records(recs) => {
                if let Some(last) = recs.last() {
                    return Some(last.order_key.clone());
                }
            }
            BlockPiece::Leaf(_) | BlockPiece::Node1(_) => return None,
        }
    }
    None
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
    dst.tree_steps += sub.tree_steps;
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
    if doc_len == 0 {
        counters.ran_to_eof = true;
        return (
            DriverState {
                text,
                tree: BlockTree::default(),
                relations: core::mem::take(relations),
                doc_span_end,
            },
            counters,
        );
    }

    let mut raw_tiles = Vec::new();
    let mut pos = 0usize;
    let mut cur_cp = CheckpointState::doc_start(profile.id());
    while pos < doc_len {
        let raw = scan_tile_at(&text, profile, pos, cur_cp, switches, &mut counters);
        cur_cp = raw.exit_state.clone();
        cur_cp.at_doc_start = false;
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
            relations.record_host_probes(host_id, ord_key.clone(), stored);
            hosts.push(InlineHostSlot {
                host_id,
                head_event_idx: rh.head_event_idx,
                in_table_cell: rh.in_table_cell,
                rel_pieces: rh.rel_pieces,
                data,
            });
        }

        let (rel_metadata, rel_items) = compile_block_record(
            &raw.block_events,
            &hosts,
            &tile_buf,
            at_doc_end,
            profile,
            (&raw.entry_state, raw.kept_depth, &raw.exit_state),
        );
        let cached_stats = BlockStats::from_tile(
            raw.tile_bytes,
            raw.read_ahead_bytes,
            &raw.entry_state,
            &raw.exit_state,
            raw.kept_depth,
            raw.tail_blank_quotes,
            &rel_items,
        );
        counters.created_blocks += 1;
        cur_byte += raw.tile_bytes;

        records.push(Arc::new(BlockRecord {
            owner_id: owner,
            order_key: ord_key,
            tile_bytes: raw.tile_bytes,
            read_ahead_bytes: raw.read_ahead_bytes,
            entry_state: raw.entry_state,
            exit_state: raw.exit_state,
            pre_cut_containers: raw.pre_cut_containers,
            kept_depth: raw.kept_depth,
            ended_with_blank: raw.ended_with_blank,
            tail_blank_quotes: raw.tail_blank_quotes,
            built_at_eof: raw.built_at_eof,
            defs: raw.defs,
            block_events: raw.block_events,
            hosts,
            rel_metadata: rel_metadata.map(Arc::new),
            rel_items: Arc::new(rel_items),
            cached_stats,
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
    counters: &mut Counters,
) -> Vec<RescanWindow> {
    let tile_count = prior.tree.tile_count();
    let new_len = new_text.len_bytes();
    let mut raw_wins: Vec<RescanWindow> = Vec::with_capacity(pos_map.edits.len());

    for edit in &pos_map.edits {
        let o_s = edit.old_range.start;
        let o_e = edit.old_range.end;
        let n_e = edit.new_range.end;

        let init_tile = match prior.tree.tile_at_byte(o_s) {
            Some((idx, t_start, rec)) => {
                if o_s == t_start + rec.tile_bytes && idx + 1 < tile_count {
                    idx + 1
                } else {
                    idx
                }
            }
            None => tile_count.saturating_sub(1),
        };
        let mut start_tile = init_tile;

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

        // Rewind predecessor tiles when lookahead, EOF extension, or immediate border cut changed.
        while start_tile > 0 {
            counters.tree_steps += 1;
            let prev_idx = start_tile - 1;
            let (p_old_start, p_rec) = prior.tree.tile_at(prev_idx).expect("prev tile");
            let p_old_end = p_old_start + p_rec.tile_bytes;
            let p_new_start = pos_map.old_to_new(p_old_start, Side::Right);
            let p_new_end = p_new_start + p_rec.tile_bytes;

            let horizon_hit =
                p_rec.read_ahead_bytes > 0 && p_old_end + p_rec.read_ahead_bytes >= o_s;
            let eof_extended = p_rec.built_at_eof && p_new_end < new_len;

            // Only the predecessor directly bordering `init_tile` (or within 2 lines for `DefinitionLists`)
            // can have its cut invalidated by bytes edited at `o_s`!
            let touches_edit = prev_idx + 1 == init_tile;
            let near_def_list = profile.has(Feature::DefinitionLists) && prev_idx + 2 >= init_tile;

            let border_broken = if touches_edit {
                predecessor_cut_broken(p_rec, new_text, p_new_start, p_new_end, profile)
            } else if near_def_list {
                line_at_has_def_marker(new_text, p_new_end)
                    || (p_new_end < new_len && line_after_blank_has_def_marker(new_text, p_new_end))
            } else {
                false
            };

            if horizon_hit || eof_extended || border_broken {
                start_tile = prev_idx;
            } else {
                break;
            }
        }

        // Prune subtrees in O(log B) via `max_reach` to find any earlier wide-lookahead tile crossing `o_s`.
        if start_tile > 0 {
            let (reach_hit, steps) = prior.tree.first_reach_tile(start_tile, o_s);
            counters.tree_steps += steps;
            if let Some(idx) = reach_hit {
                start_tile = idx;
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

fn line_at_has_def_marker(store: &TextStore, at_byte: usize) -> bool {
    if at_byte >= store.len_bytes() {
        return false;
    }
    let l_end = store.next_line_end(at_byte);
    let mut line = Vec::new();
    store.read_into(Bounds::new(at_byte, l_end.min(at_byte + 256)), &mut line);
    crate::construct::definition_body::marks(&line, 0)
}

fn line_after_blank_has_def_marker(store: &TextStore, at_byte: usize) -> bool {
    let len = store.len_bytes();
    if at_byte >= len {
        return false;
    }
    let l1_end = store.next_line_end(at_byte);
    if l1_end >= len {
        return false;
    }
    let l2_end = store.next_line_end(l1_end);
    let mut buf = Vec::new();
    store.read_into(Bounds::new(at_byte, l2_end.min(at_byte + 512)), &mut buf);
    crate::construct::definition_body::blank_at(&buf, 0)
        .is_some_and(|after| crate::construct::definition_body::marks(&buf, after))
}

fn predecessor_cut_broken(
    p_rec: &BlockRecord,
    store: &TextStore,
    p_new_start: usize,
    p_new_end: usize,
    profile: &DialectProfile,
) -> bool {
    if !p_rec.ended_with_blank {
        // Non-blank cut (e.g. tight list item or heading): rewind 1 tile so `scan_tile_at` re-verifies cut!
        return true;
    }
    if p_new_end <= p_new_start || p_new_end > store.len_bytes() {
        return true;
    }
    if p_new_end >= store.len_bytes() {
        // Next tile became empty / EOF -> `p_rec` is now at EOF (`built_at_eof` changed)!
        return !p_rec.built_at_eof;
    }

    let next_end = store.next_line_end(p_new_end);
    let mut next_line = Vec::new();
    store.read_into(Bounds::new(p_new_end, next_end), &mut next_line);

    if profile.has(Feature::DefinitionLists)
        && (crate::construct::definition_body::marks(&next_line, 0)
            || line_after_blank_has_def_marker(store, p_new_end))
    {
        return true;
    }

    let probe = probe_line_prefix(
        &next_line,
        0,
        next_line.len(),
        &p_rec.pre_cut_containers,
        (false, false, false),
        profile,
    );

    // If `next_line` became blank, a directive closer `:::`, or changed how many `pre_cut_containers` continue,
    // `p_rec`'s cut boundary or `exit_state` changed!
    probe.is_flow_blank
        || probe.is_directive_closer
        || probe.continued_in != p_rec.exit_state.containers.len()
}

#[allow(clippy::struct_excessive_bools)]
struct LineProbe {
    continued_in: usize,
    pierced: bool,
    is_directive_closer: bool,
    is_flow_blank: bool,
    has_no_flow_bytes: bool,
}

fn probe_line_prefix(
    window: &[u8],
    line_start: usize,
    line_end: usize,
    frames_in: &[ContainerFrame],
    (open, interrupt, concrete): (bool, bool, bool),
    profile: &DialectProfile,
) -> LineProbe {
    let ps = ParseState {
        bytes: window,
        definitions: Definitions::default(),
        profile: Some(profile),
        lookup: None,
        max_seen: Cell::new(0),
        lookup_calls: Cell::new(0),
    };
    let pt = Point {
        line: 1,
        column: 1,
        index: line_start,
        vs: 0,
    };
    let mut scratch = Tokenizer::new(pt.clone(), &ps);
    let mut child = Tokenizer::new(pt, &ps);
    child.interrupt = interrupt;
    child.concrete = concrete;
    scratch.document.child = Some(Box::new(child));
    scratch.document.open = open;
    scratch.document.exits.push(None);

    for f in frames_in {
        scratch.stack.push(f.kind.name());
        scratch.document.stack.push(ContainerState {
            kind: f.kind,
            blank_initial: f.blank_initial,
            size: f.size,
            closed: f.closed,
            resume: Resume::Open,
        });
    }

    let init = State::Next(StateName::Document(if frames_in.is_empty() {
        document::Step::ContainerNewBefore
    } else {
        document::Step::ContainerOldBefore
    }));
    let _ = scratch.push((line_start, 0), (line_end, 0), init);

    let is_directive_closer = scratch
        .document
        .stack
        .iter()
        .enumerate()
        .any(|(i, c)| c.closed && !frames_in.get(i).is_some_and(|f| f.closed));
    let open_rem = scratch
        .document
        .stack
        .iter()
        .take_while(|c| c.resume == Resume::Open)
        .count();
    let continued_in = scratch.document.continued.min(open_rem);
    let pierced = scratch.document.child.as_ref().is_some_and(|c| c.pierce);
    let flow_start = scratch
        .document
        .data
        .map_or(line_end, |ev_idx| scratch.events[ev_idx].point.index);
    let is_flow_blank =
        !pierced && !is_directive_closer && is_blank_slice(&window[flow_start..line_end]);
    let has_no_flow_bytes = flow_start >= line_end;

    LineProbe {
        continued_in,
        pierced,
        is_directive_closer,
        is_flow_blank,
        has_no_flow_bytes,
    }
}

fn tok_stack_to_frames(
    stack: &[ContainerState],
    in_frames: &[ContainerFrame],
) -> Vec<ContainerFrame> {
    let mut out = Vec::with_capacity(stack.len());
    for (idx, cs) in stack.iter().enumerate() {
        if cs.resume == Resume::Exited {
            continue;
        }
        let marker = if cs.resume == Resume::Open && idx < in_frames.len() {
            in_frames[idx].marker
        } else {
            0
        };
        out.push(ContainerFrame {
            kind: cs.kind,
            size: cs.size,
            blank_initial: cs.blank_initial,
            closed: cs.closed,
            marker,
        });
    }
    out
}

/// Scan a single self-contained top-level or container-interior tile starting at `tile_start` in `store`.
#[allow(clippy::too_many_lines)]
fn scan_tile_at(
    store: &TextStore,
    profile: &DialectProfile,
    tile_start: usize,
    entry_state: CheckpointState,
    switches: FaultSwitch,
    counters: &mut Counters,
) -> RawTile {
    let doc_len = store.len_bytes();
    let in_frames = &entry_state.containers;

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

        for f in in_frames.iter() {
            tok.enter(f.kind.name());
            tok.document.stack.push(ContainerState {
                kind: f.kind,
                blank_initial: f.blank_initial,
                size: f.size,
                closed: f.closed,
                resume: Resume::Open,
            });
        }
        if let Some(exited_kind) = entry_state.exited {
            tok.document.stack.push(ContainerState {
                kind: exited_kind,
                blank_initial: false,
                size: 0,
                closed: false,
                resume: Resume::Exited,
            });
        }
        let mut state =
            document::prepare_tile(&mut tok, entry_state.at_doc_start, entry_state.flow);

        let mut cur = 0usize;
        let mut lines_fed = 0usize;
        let mut saw_filled = false;
        let mut last_line_blank = false;
        let mut need_wider = false;
        let mut cut_rel = window.len();
        let mut cut_at_eof = win_at_eof;
        let mut keep_stack_len = 0usize;
        let mut cut_pierced = false;

        while cur < window.len() {
            let mut l_end = raw_line_end(&window, cur);
            let has_break = ends_with_break(&window[cur..l_end]);
            if !has_break && !win_at_eof {
                need_wider = true;
                break;
            }
            if profile.has(Feature::DefinitionLists)
                && !win_at_eof
                && lines_available(&window, cur) < 3
            {
                need_wider = true;
                break;
            }

            state = tok.push((cur, 0), (l_end, 0), state);
            lines_fed += 1;

            if parse_state.max_seen.get() >= window.len() && !win_at_eof {
                need_wider = true;
                break;
            }

            if l_end == window.len() && win_at_eof {
                cut_rel = l_end;
                cut_at_eof = true;
                keep_stack_len = 0;
                break;
            }

            if state == State::Next(StateName::Document(document::Step::FlowEnd)) {
                state = document::settle_line_end(&mut tok);
                if parse_state.max_seen.get() >= window.len() && !win_at_eof {
                    need_wider = true;
                    break;
                }
            }

            let line_pure_blank = is_line_pure_blank(&tok, cur);
            last_line_blank = line_pure_blank;
            if !line_pure_blank {
                saw_filled = true;
            }

            if !saw_filled {
                cur = l_end;
                continue;
            }

            if state == State::Next(StateName::Document(document::Step::ContainerOldBefore)) {
                let mut done_scan = false;
                // Absorb any contiguous flow-blank continuation lines before probing cut!
                loop {
                    if l_end == window.len() {
                        if win_at_eof {
                            cut_rel = l_end;
                            cut_at_eof = true;
                            keep_stack_len = 0;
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
                    if !win_at_eof && lines_available(&window, l_end) < 3 {
                        need_wider = true;
                        break;
                    }

                    let cur_frames = tok_stack_to_frames(&tok.document.stack, in_frames);
                    let (child_interrupt, child_concrete) = tok
                        .document
                        .child
                        .as_ref()
                        .map_or((false, false), |c| (c.interrupt, c.concrete));
                    let probe = probe_line_prefix(
                        &window,
                        l_end,
                        next_end,
                        &cur_frames,
                        (tok.document.open, child_interrupt, child_concrete),
                        profile,
                    );

                    if probe.is_flow_blank
                        && tok.document.closer.is_none()
                        && tok
                            .document
                            .child
                            .as_ref()
                            .is_some_and(|c| !c.concrete && c.term.is_none())
                    {
                        if next_end == window.len() && win_at_eof {
                            state = tok.push((l_end, 0), (next_end, 0), state);
                            lines_fed += 1;
                            last_line_blank = true;
                            cut_rel = next_end;
                            cut_at_eof = true;
                            keep_stack_len = 0;
                            done_scan = true;
                            break;
                        }
                        state = tok.push((l_end, 0), (next_end, 0), state);
                        lines_fed += 1;
                        if state == State::Next(StateName::Document(document::Step::FlowEnd)) {
                            state = document::settle_line_end(&mut tok);
                        }
                        last_line_blank = true;
                        l_end = next_end;
                        continue;
                    }

                    if let Some(keep_len) =
                        decide_cut_at(&tok, &probe, &window, l_end, next_end, switches)
                    {
                        cut_rel = l_end;
                        cut_at_eof = false;
                        keep_stack_len = keep_len;
                        cut_pierced = probe.pierced;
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

        let pre_cut_vec = tok_stack_to_frames(&tok.document.stack, in_frames);
        let raw_exit_stack = if cut_at_eof {
            Vec::new()
        } else {
            tok.document.stack[..keep_stack_len.min(tok.document.stack.len())].to_vec()
        };
        let kept_depth = raw_exit_stack
            .iter()
            .take_while(|c| c.resume == Resume::Open)
            .count();
        let exited = (!cut_at_eof)
            .then(|| {
                tok.document
                    .stack
                    .get(raw_exit_stack.len())
                    .filter(|c| c.resume != Resume::Exited)
                    .map(|c| c.kind)
            })
            .flatten();

        let (exit_flow, keep_flow_open) =
            if !cut_at_eof && keep_stack_len == pre_cut_vec.len() && !cut_pierced {
                if let Some(child) = tok.document.child.as_ref() {
                    if child.stack.as_slice() == [Name::CodeFenced] {
                        if switches.weak_fence_check {
                            (FlowState::Idle, false)
                        } else {
                            (child.flow, true)
                        }
                    } else if !last_line_blank
                        && child.stack.is_empty()
                        && child_ended_with_table(child)
                    {
                        (child.flow, false)
                    } else {
                        (FlowState::Idle, false)
                    }
                } else {
                    (FlowState::Idle, false)
                }
            } else {
                (FlowState::Idle, false)
            };

        if cut_at_eof {
            let _ = tok.flush(state, true);
        } else {
            let _ = document::finish_cut_tile(&mut tok, raw_exit_stack.len(), keep_flow_open);
        }

        let max_seen = parse_state.max_seen.get();
        let mut events = tok.events;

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

        let exit_frames =
            build_exit_frames(&raw_exit_stack, kept_depth, in_frames, &events, tile_slice);
        let pre_cut_containers =
            build_pre_cut_frames(&pre_cut_vec, &exit_frames, &events, tile_slice);
        let exit_state = CheckpointState::new(profile.id(), false, exited, exit_flow, &exit_frames);
        let tail_quotes = compute_tail_blank_quotes(tile_slice);

        let defs = extract_defs(&events, tile_slice);
        let raw_hosts = extract_raw_hosts(&events);
        let read_ahead_bytes = max_seen.saturating_sub(cut_rel);

        return RawTile {
            tile_bytes: cut_rel,
            read_ahead_bytes,
            entry_state,
            exit_state,
            pre_cut_containers,
            kept_depth,
            ended_with_blank: last_line_blank,
            tail_blank_quotes: tail_quotes,
            built_at_eof: cut_at_eof,
            block_events: Arc::new(events),
            raw_hosts,
            defs,
        };
    }
}

fn child_ended_with_table(child: &Tokenizer) -> bool {
    !child.events.is_empty()
        && matches!(
            child.events[skip::opt_back(
                &child.events,
                child.events.len() - 1,
                &[Name::LineEnding, Name::SpaceOrTab],
            )]
            .name,
            Name::TableHead | Name::TableRow
        )
}

fn is_line_pure_blank(tok: &Tokenizer, line_start_byte: usize) -> bool {
    for ev in tok.events.iter().rev() {
        if ev.point.index < line_start_byte {
            break;
        }
        if ev.kind == EventKind::Enter
            && !matches!(
                ev.name,
                Name::SpaceOrTab
                    | Name::ContainerIndent
                    | Name::BlockQuotePrefix
                    | Name::BlockQuoteMarker
                    | Name::Data
            )
        {
            return false;
        }
    }
    let Some(ch) = tok.document.child.as_ref() else {
        return false;
    };
    let mut saw_blank_eol = false;
    for ev in ch.events.iter().rev() {
        if ev.point.index < line_start_byte {
            break;
        }
        if ev.kind == EventKind::Enter {
            if ev.name == Name::BlankLineEnding {
                saw_blank_eol = true;
            } else if ev.name != Name::SpaceOrTab {
                return false;
            }
        }
    }
    saw_blank_eol
}

fn decide_cut_at(
    tok: &Tokenizer,
    probe: &LineProbe,
    window: &[u8],
    next_start: usize,
    next_end: usize,
    switches: FaultSwitch,
) -> Option<usize> {
    if tok.document.closer.is_some() || probe.is_directive_closer {
        return None;
    }
    let child = tok.document.child.as_ref()?;
    if child.term.is_some() {
        return None;
    }
    if child.stack.as_slice() == [Name::CodeFenced] {
        if probe.has_no_flow_bytes {
            return None;
        }
        if !tok.document.stack.is_empty() && (probe.is_flow_blank || switches.weak_fence_check) {
            return None;
        }
        return Some(probe.continued_in);
    }
    if child.concrete {
        return None;
    }

    // Subcase A: Flow leaf is completely closed (`!open && child.stack.is_empty() && !interrupt`)!
    if !tok.document.open && child.stack.is_empty() && !child.interrupt {
        return Some(probe.continued_in);
    }

    // Subcase B: Indented code open, and next line either exits container, pierces, or fails 4-col indent!
    if !tok.document.open && child.stack.as_slice() == [Name::CodeIndented] {
        if probe.continued_in < tok.document.stack.len() || probe.pierced {
            return Some(probe.continued_in);
        }
        let (indent_cols, _) = line_indent_after_containers(tok, window, next_start, next_end);
        if indent_cols < 4 {
            return Some(probe.continued_in);
        }
        return None;
    }

    // Subcase C: Open non-concrete flow (`Paragraph` / candidate `TableHead` / `BlockIdentifierLine` / `Callout` header)
    // pierced by a new container!
    if tok.document.open && probe.pierced {
        return Some(probe.continued_in);
    }

    None
}

fn line_indent_after_containers(
    tok: &Tokenizer,
    window: &[u8],
    line_start: usize,
    line_end: usize,
) -> (usize, Option<u8>) {
    // Re-run prefix consume to find exact column after continued containers.
    let ps = ParseState {
        bytes: window,
        definitions: Definitions::default(),
        profile: tok.parse_state.profile,
        lookup: None,
        max_seen: Cell::new(0),
        lookup_calls: Cell::new(0),
    };
    let pt = Point {
        line: 1,
        column: 1,
        index: line_start,
        vs: 0,
    };
    let mut scratch = Tokenizer::new(pt.clone(), &ps);
    scratch.document.child = Some(Box::new(Tokenizer::new(pt, &ps)));
    scratch.document.exits.push(None);
    for cs in &tok.document.stack {
        scratch.stack.push(cs.kind.name());
        scratch.document.stack.push(*cs);
    }
    let init = State::Next(StateName::Document(if tok.document.stack.is_empty() {
        document::Step::ContainerNewBefore
    } else {
        document::Step::ContainerOldBefore
    }));
    let _ = scratch.push((line_start, 0), (line_end, 0), init);
    let flow_idx = scratch
        .document
        .data
        .map_or(line_end, |ev_i| scratch.events[ev_i].point.index);
    line_indent_and_first(&window[..line_end], flow_idx)
}

fn build_exit_frames(
    raw_exit_stack: &[ContainerState],
    kept_depth: usize,
    in_frames: &[ContainerFrame],
    events: &[Event],
    tile_slice: &[u8],
) -> Vec<ContainerFrame> {
    if raw_exit_stack.is_empty() {
        return Vec::new();
    }
    let mut exits = vec![0usize; events.len()];
    let mut st = Vec::new();
    for (i, ev) in events.iter().enumerate() {
        if ev.kind == EventKind::Enter {
            st.push(i);
        } else if let Some(en) = st.pop() {
            exits[en] = i;
        }
    }

    let mut out = Vec::with_capacity(raw_exit_stack.len());
    for (idx, cs) in raw_exit_stack.iter().enumerate().take(kept_depth) {
        out.push(ContainerFrame {
            kind: cs.kind,
            size: cs.size,
            blank_initial: cs.blank_initial,
            closed: cs.closed,
            marker: in_frames[idx].marker,
        });
    }

    let (mut cur_from, mut cur_to) = if kept_depth == 0 {
        (0usize, events.len())
    } else {
        (kept_depth, exits[kept_depth - 1])
    };

    for cs in raw_exit_stack.iter().skip(kept_depth) {
        let want = cs.kind.name();
        let last_ch = top_last_enter(events, &exits, cur_from, cur_to);
        let mut chosen = last_ch.unwrap_or(0);
        if let Some(ch) = last_ch {
            let nm = events[ch].name;
            if nm == want {
                chosen = ch;
            } else if matches!(nm, Name::ListOrdered | Name::ListUnordered) {
                if let Some(sub) = top_last_enter(events, &exits, ch + 1, exits[ch]) {
                    chosen = sub;
                }
            } else if nm == Name::DefinitionList {
                if let Some(di) = top_last_enter(events, &exits, ch + 1, exits[ch]) {
                    if let Some(db) =
                        last_enter_named(events, &exits, di + 1, exits[di], Name::DefinitionBody)
                    {
                        chosen = db;
                    }
                }
            }
        }
        let marker = if cs.kind == Container::ListItem {
            let m_idx = skip::to(events, chosen, &[Name::ListItemMarker]);
            if m_idx < events.len() {
                tile_slice
                    .get(events[m_idx].point.index)
                    .copied()
                    .unwrap_or(b'-')
            } else {
                b'-'
            }
        } else {
            0
        };
        out.push(ContainerFrame {
            kind: cs.kind,
            size: cs.size,
            blank_initial: cs.blank_initial,
            closed: cs.closed,
            marker,
        });
        cur_from = chosen + 1;
        cur_to = exits[chosen];
    }

    out
}

fn build_pre_cut_frames(
    pre_cut_vec: &[ContainerFrame],
    exit_frames: &[ContainerFrame],
    events: &[Event],
    tile_slice: &[u8],
) -> Arc<[ContainerFrame]> {
    if pre_cut_vec.is_empty() {
        return CheckpointState::doc_start(crate::session::ProfileId(0)).containers;
    }
    let mut out = pre_cut_vec.to_vec();
    for (idx, ef) in exit_frames.iter().enumerate() {
        if idx < out.len() {
            out[idx].marker = ef.marker;
        }
    }
    let last_marker = find_last_list_marker(events, tile_slice);
    for slot in &mut out {
        if slot.kind == Container::ListItem && slot.marker == 0 {
            slot.marker = last_marker.unwrap_or(b'-');
        }
    }
    Arc::from(out)
}

fn top_last_enter(events: &[Event], exits: &[usize], from: usize, to: usize) -> Option<usize> {
    let mut idx = from;
    let mut last = None;
    while idx < to {
        if events[idx].kind == EventKind::Enter {
            last = Some(idx);
            idx = exits[idx] + 1;
        } else {
            idx += 1;
        }
    }
    last
}

fn last_enter_named(
    events: &[Event],
    exits: &[usize],
    from: usize,
    to: usize,
    want: Name,
) -> Option<usize> {
    let mut idx = from;
    let mut last = None;
    while idx < to {
        if events[idx].kind == EventKind::Enter {
            if events[idx].name == want {
                last = Some(idx);
            }
            idx = exits[idx] + 1;
        } else {
            idx += 1;
        }
    }
    last
}

fn compute_tail_blank_quotes(tile_slice: &[u8]) -> Option<u16> {
    let last_b = *tile_slice.last()?;
    if !matches!(last_b, b'\n' | b'\r') {
        return None;
    }
    let mut cur = tile_slice.len() - 1;
    if last_b == b'\n' && cur > 0 && tile_slice[cur - 1] == b'\r' {
        cur -= 1;
    }
    let mut quotes: u16 = 0;
    while cur > 0 && !matches!(tile_slice[cur - 1], b'\n' | b'\r') {
        cur -= 1;
        match tile_slice[cur] {
            b' ' | b'\t' | b'\r' => {}
            b'>' => quotes = quotes.saturating_add(1),
            _ => return None,
        }
    }
    Some(quotes)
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
    (entry_state, kept_depth, exit_state): (&CheckpointState, usize, &CheckpointState),
) -> (Option<Node>, Vec<TileItem>) {
    if hosts.is_empty() {
        return compile_tile_items(
            TileCompileInput {
                events: block_events,
                bytes: tile_bytes,
                at_doc_end,
                custom_tokens: &[],
                profile: Some(profile),
                in_depth: entry_state.containers.len(),
                kept_depth,
                entry_flow: entry_state.flow,
                exit_flow: exit_state.flow,
                exit_frames: &exit_state.containers,
            },
            &entry_state.containers,
        );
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

    compile_tile_items(
        TileCompileInput {
            events: &expanded,
            bytes: tile_bytes,
            at_doc_end,
            custom_tokens: &custom_tokens,
            profile: Some(profile),
            in_depth: entry_state.containers.len(),
            kept_depth,
            entry_flow: entry_state.flow,
            exit_flow: exit_state.flow,
            exit_frames: &exit_state.containers,
        },
        &entry_state.containers,
    )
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
