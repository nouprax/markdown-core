//! Document-order lexicographic keys (`OrderKey`) and semantic dependency index (`RelationIndex`).
//!
//! Tracks link reference definitions (`[id]: /url`) and footnote definitions (`[^id]:`),
//! selects winners in exact document source order in `O(1)` via `OrderKey`, and maintains
//! forward/reverse dependency edges (including unresolved misses) per `HostId` and `OwnerId`.

use crate::session::{HostId, OwnerId, ResolvedRef};
use std::collections::BTreeSet;
use std::sync::Arc;

const ORDER_STEP: u64 = 1 << 24;

/// Arbitrary-precision lexicographic sort key maintaining exact document order
/// without renumbering untouched blocks. Every valid `OrderKey` ends with a non-zero `u64`.
#[derive(Clone, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct OrderKey(pub Vec<u64>);

impl OrderKey {
    /// Generate `count` strictly increasing `OrderKey`s strictly between `left` and `right`.
    pub fn between(left: Option<&Self>, right: Option<&Self>, count: usize) -> Vec<Self> {
        if count == 0 {
            return Vec::new();
        }
        let n = count as u64;
        match (left.map(|k| k.0.as_slice()), right.map(|k| k.0.as_slice())) {
            (None, None) => (0..count)
                .map(|i| Self(vec![((i as u64) + 1) * ORDER_STEP]))
                .collect(),
            (Some(l), None) => {
                let top = l[0];
                if n < (u64::MAX / ORDER_STEP) && u64::MAX - top > n * ORDER_STEP {
                    (0..count)
                        .map(|i| Self(vec![top + ((i as u64) + 1) * ORDER_STEP]))
                        .collect()
                } else if u64::MAX - top > n {
                    (0..count)
                        .map(|i| Self(vec![top + (i as u64) + 1]))
                        .collect()
                } else {
                    (0..count)
                        .map(|i| {
                            let mut v = l.to_vec();
                            v.push(((i as u64) + 1) * ORDER_STEP);
                            Self(v)
                        })
                        .collect()
                }
            }
            (None, Some(r)) => {
                let d = r.iter().position(|&x| x > 0).expect("non-zero right key");
                let r_d = r[d];
                if r_d > n {
                    let step = (r_d / (n + 1)).max(1);
                    (0..count)
                        .map(|i| {
                            let mut v = vec![0u64; d];
                            let idx1 = (i as u64) + 1;
                            let val = if step > 1 && idx1 < (u64::MAX / step) && step * idx1 < r_d {
                                step * idx1
                            } else {
                                idx1
                            };
                            v.push(val);
                            Self(v)
                        })
                        .collect()
                } else {
                    (0..count)
                        .map(|i| {
                            let mut v = vec![0u64; d + 1];
                            v.push(((i as u64) + 1) * ORDER_STEP);
                            Self(v)
                        })
                        .collect()
                }
            }
            (Some(left_s), Some(right_s)) => {
                debug_assert!(left_s < right_s, "expected left < right OrderKey");
                let common = left_s.len().min(right_s.len());
                let mut diff_at = None;
                for idx in 0..common {
                    if left_s[idx] != right_s[idx] {
                        diff_at = Some(idx);
                        break;
                    }
                }
                if let Some(diff_pos) = diff_at {
                    let l_val = left_s[diff_pos];
                    let r_val = right_s[diff_pos];
                    let span = r_val - l_val;
                    if span > n {
                        let step = (span / (n + 1)).max(1);
                        (0..count)
                            .map(|i| {
                                let mut out_vec = left_s[..diff_pos].to_vec();
                                let val = if step > 1 && l_val + step * ((i as u64) + 1) < r_val {
                                    l_val + step * ((i as u64) + 1)
                                } else {
                                    l_val + (i as u64) + 1
                                };
                                out_vec.push(val);
                                Self(out_vec)
                            })
                            .collect()
                    } else {
                        (0..count)
                            .map(|i| {
                                let mut out_vec = left_s.to_vec();
                                out_vec.push(((i as u64) + 1) * ORDER_STEP);
                                Self(out_vec)
                            })
                            .collect()
                    }
                } else {
                    // `left_s` is a strict prefix of `right_s`; find first non-zero limb past `left_s.len()`.
                    let diff_pos = (left_s.len()..right_s.len())
                        .find(|&idx| right_s[idx] > 0)
                        .expect("strict suffix of right key must have non-zero limb");
                    let r_val = right_s[diff_pos];
                    if r_val > n {
                        let step = (r_val / (n + 1)).max(1);
                        (0..count)
                            .map(|i| {
                                let mut out_vec = right_s[..diff_pos].to_vec();
                                let val = if step > 1 && step * ((i as u64) + 1) < r_val {
                                    step * ((i as u64) + 1)
                                } else {
                                    (i as u64) + 1
                                };
                                out_vec.push(val);
                                Self(out_vec)
                            })
                            .collect()
                    } else {
                        (0..count)
                            .map(|i| {
                                let mut out_vec = right_s[..diff_pos].to_vec();
                                out_vec.push(0);
                                out_vec.push(((i as u64) + 1) * ORDER_STEP);
                                Self(out_vec)
                            })
                            .collect()
                    }
                }
            }
        }
    }
}

/// Read-only lookup trait queried by inline bracket resolution.
pub trait DefLookup: std::fmt::Debug {
    fn has_link(&self, normalized: &str) -> bool;
    fn has_note(&self, normalized: &str) -> bool;
}

/// Normalized semantic definition key.
#[derive(Clone, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub enum DefKey {
    LinkRef(String),
    Footnote(String),
}

/// Definition contributed by a block owner.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DefRecord {
    pub local_ord: u32,
    pub key: DefKey,
    pub destination: String,
    pub title: Option<String>,
}

/// Candidate stored inside [`RelationIndex`].
#[derive(Clone, Debug, Eq, PartialEq)]
struct Candidate {
    owner: OwnerId,
    destination: String,
    title: Option<String>,
}

/// Summary of remote invalidations produced by an index batch update.
#[derive(Debug, Default, Eq, PartialEq)]
pub struct IndexOutcome {
    /// Hosts whose probed `DefKey` changed presence (`None <-> Some`), requiring inline reparse.
    pub presence_hosts: BTreeSet<HostId>,
    /// Hosts whose probed `DefKey` kept presence (`Some -> Some`) while winning value changed.
    pub value_hosts: BTreeSet<HostId>,
    /// Number of distinct `DefKey` entries inspected during winner recomputation.
    pub touched_key_count: usize,
    /// Number of candidate insertions and removals performed.
    pub mutation_count: usize,
}

const SHARD_WIDTH: usize = 64;

impl DefKey {
    fn key_parts(&self) -> (u8, &str) {
        match self {
            Self::LinkRef(s) => (0, s.as_str()),
            Self::Footnote(s) => (1, s.as_str()),
        }
    }
}

#[allow(clippy::cast_possible_truncation)]
fn mul_u64(a: u64, b: u64) -> u64 {
    ((u128::from(a) * u128::from(b)) & u128::from(u64::MAX)) as u64
}

fn find_slot<T, F>(slice: &[T], mut cmp: F) -> Result<usize, usize>
where
    F: FnMut(&T) -> std::cmp::Ordering,
{
    let mut lo = 0usize;
    let mut hi = slice.len();
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        let ord = cmp(&slice[mid]);
        if ord == std::cmp::Ordering::Less {
            lo = mid + 1;
        } else if ord == std::cmp::Ordering::Equal {
            return Ok(mid);
        } else {
            hi = mid;
        }
    }
    Err(lo)
}

#[allow(clippy::cast_possible_truncation)]
fn hash_def(kind_mark: u8, text: &str) -> (usize, usize) {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325 ^ u64::from(kind_mark);
    h = mul_u64(h, 0x0100_0000_01b3);
    for &b in text.as_bytes() {
        h ^= u64::from(b);
        h = mul_u64(h, 0x0100_0000_01b3);
    }
    h ^= h >> 32;
    ((h as usize) & 63, ((h >> 6) as usize) & 63)
}

#[allow(clippy::cast_possible_truncation)]
fn hash_id(val: u64) -> (usize, usize) {
    let mut h = mul_u64(val, 0x9e37_79b9_7f4a_7c15);
    h = mul_u64(h ^ (h >> 30), 0xbf58_476d_1ce4_e5b9);
    h ^= h >> 31;
    ((h as usize) & 63, ((h >> 6) as usize) & 63)
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct DefSlot {
    key: DefKey,
    candidates: Vec<((OrderKey, u32), Candidate)>,
    dependents: Vec<HostId>,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
struct DefLeaf {
    slots: Vec<DefSlot>,
}

#[derive(Clone, Debug)]
struct DefBank {
    leaves: Vec<Arc<DefLeaf>>,
}

#[derive(Clone, Debug)]
struct DefRoot {
    banks: Vec<Arc<DefBank>>,
}

impl Default for DefRoot {
    fn default() -> Self {
        let vacant_leaf = Arc::new(DefLeaf::default());
        let vacant_bank = Arc::new(DefBank {
            leaves: vec![vacant_leaf; SHARD_WIDTH],
        });
        Self {
            banks: vec![vacant_bank; SHARD_WIDTH],
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct OwnerSlot {
    owner: OwnerId,
    records: Vec<(DefKey, OrderKey, u32)>,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
struct OwnerLeaf {
    slots: Vec<OwnerSlot>,
}

#[derive(Clone, Debug)]
struct OwnerBank {
    leaves: Vec<Arc<OwnerLeaf>>,
}

#[derive(Clone, Debug)]
struct OwnerRoot {
    banks: Vec<Arc<OwnerBank>>,
}

impl Default for OwnerRoot {
    fn default() -> Self {
        let vacant_leaf = Arc::new(OwnerLeaf::default());
        let vacant_bank = Arc::new(OwnerBank {
            leaves: vec![vacant_leaf; SHARD_WIDTH],
        });
        Self {
            banks: vec![vacant_bank; SHARD_WIDTH],
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct HostSlot {
    host: HostId,
    order_key: OrderKey,
    probes: Vec<DefKey>,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
struct HostLeaf {
    slots: Vec<HostSlot>,
}

#[derive(Clone, Debug)]
struct HostBank {
    leaves: Vec<Arc<HostLeaf>>,
}

#[derive(Clone, Debug)]
struct HostRoot {
    banks: Vec<Arc<HostBank>>,
}

impl Default for HostRoot {
    fn default() -> Self {
        let vacant_leaf = Arc::new(HostLeaf::default());
        let vacant_bank = Arc::new(HostBank {
            leaves: vec![vacant_leaf; SHARD_WIDTH],
        });
        Self {
            banks: vec![vacant_bank; SHARD_WIDTH],
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct OrderSlot {
    owner: OwnerId,
    order_key: OrderKey,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
struct OrderLeaf {
    slots: Vec<OrderSlot>,
}

#[derive(Clone, Debug)]
struct OrderBank {
    leaves: Vec<Arc<OrderLeaf>>,
}

#[derive(Clone, Debug)]
struct OrderRoot {
    banks: Vec<Arc<OrderBank>>,
}

impl Default for OrderRoot {
    fn default() -> Self {
        let vacant_leaf = Arc::new(OrderLeaf::default());
        let vacant_bank = Arc::new(OrderBank {
            leaves: vec![vacant_leaf; SHARD_WIDTH],
        });
        Self {
            banks: vec![vacant_bank; SHARD_WIDTH],
        }
    }
}

/// Persistent `Arc`-shared semantic index mapping definitions to winners and dependent inline hosts.
///
/// Cloning a [`RelationIndex`] across snapshots is `O(1)` (three `Arc` increments, zero heap allocations),
/// and mutations copy-on-write only touched `64 x 64` leaf shards in `O(touched)`.
#[derive(Debug, Default)]
pub struct RelationIndex {
    defs: Arc<DefRoot>,
    owners: Arc<OwnerRoot>,
    hosts: Arc<HostRoot>,
    /// `OwnerId -> OrderKey` of each tile, written for created and removed owners alone.
    orders: Arc<OrderRoot>,
}

impl Clone for RelationIndex {
    fn clone(&self) -> Self {
        Self {
            defs: Arc::clone(&self.defs),
            owners: Arc::clone(&self.owners),
            hosts: Arc::clone(&self.hosts),
            orders: Arc::clone(&self.orders),
        }
    }
}

impl DefLookup for RelationIndex {
    fn has_link(&self, normalized: &str) -> bool {
        self.def_slot_parts(0, normalized)
            .is_some_and(|slot| !slot.candidates.is_empty())
    }

    fn has_note(&self, normalized: &str) -> bool {
        self.def_slot_parts(1, normalized)
            .is_some_and(|slot| !slot.candidates.is_empty())
    }
}

impl RelationIndex {
    /// Raw root allocation addresses `(defs, owners, hosts)` for `O(1)` sharing assertions.
    pub fn shared_root_addrs(&self) -> (usize, usize, usize) {
        (
            Arc::as_ptr(&self.defs) as usize,
            Arc::as_ptr(&self.owners) as usize,
            Arc::as_ptr(&self.hosts) as usize,
        )
    }

    /// Count of `DefLeaf` shards (`0..=4096`) pointer-shared with `other`.
    pub fn shared_def_leaves(&self, other: &Self) -> usize {
        let mut count = 0usize;
        for b_idx in 0..SHARD_WIDTH {
            let b_left = &self.defs.banks[b_idx];
            let b_right = &other.defs.banks[b_idx];
            if Arc::ptr_eq(b_left, b_right) {
                count += SHARD_WIDTH;
                continue;
            }
            for l_idx in 0..SHARD_WIDTH {
                if Arc::ptr_eq(&b_left.leaves[l_idx], &b_right.leaves[l_idx]) {
                    count += 1;
                }
            }
        }
        count
    }

    fn def_slot_parts(&self, kind_mark: u8, text: &str) -> Option<&DefSlot> {
        let (b_idx, l_idx) = hash_def(kind_mark, text);
        let leaf = &self.defs.banks[b_idx].leaves[l_idx];
        let pos = find_slot(&leaf.slots, |s| s.key.key_parts().cmp(&(kind_mark, text))).ok()?;
        Some(&leaf.slots[pos])
    }

    fn def_slot(&self, key: &DefKey) -> Option<&DefSlot> {
        let (kind_mark, text) = key.key_parts();
        self.def_slot_parts(kind_mark, text)
    }

    fn def_slot_or_insert_mut(&mut self, key: &DefKey) -> &mut DefSlot {
        let (kind_mark, text) = key.key_parts();
        let (b_idx, l_idx) = hash_def(kind_mark, text);
        let root = Arc::make_mut(&mut self.defs);
        let bank = Arc::make_mut(&mut root.banks[b_idx]);
        let leaf = Arc::make_mut(&mut bank.leaves[l_idx]);
        match find_slot(&leaf.slots, |s| s.key.key_parts().cmp(&(kind_mark, text))) {
            Ok(pos) => &mut leaf.slots[pos],
            Err(ins) => {
                leaf.slots.insert(
                    ins,
                    DefSlot {
                        key: key.clone(),
                        candidates: Vec::new(),
                        dependents: Vec::new(),
                    },
                );
                &mut leaf.slots[ins]
            }
        }
    }

    fn prune_def_slot_if_vacant(&mut self, key: &DefKey) {
        let (kind_mark, text) = key.key_parts();
        let (b_idx, l_idx) = hash_def(kind_mark, text);
        let needs_prune = find_slot(&self.defs.banks[b_idx].leaves[l_idx].slots, |s| {
            s.key.key_parts().cmp(&(kind_mark, text))
        })
        .is_ok_and(|pos| {
            let s = &self.defs.banks[b_idx].leaves[l_idx].slots[pos];
            s.candidates.is_empty() && s.dependents.is_empty()
        });
        if !needs_prune {
            return;
        }
        let root = Arc::make_mut(&mut self.defs);
        let bank = Arc::make_mut(&mut root.banks[b_idx]);
        let leaf = Arc::make_mut(&mut bank.leaves[l_idx]);
        if let Ok(pos) = find_slot(&leaf.slots, |s| s.key.key_parts().cmp(&(kind_mark, text))) {
            if leaf.slots[pos].candidates.is_empty() && leaf.slots[pos].dependents.is_empty() {
                leaf.slots.remove(pos);
            }
        }
    }

    fn owner_take(&mut self, owner: OwnerId) -> Option<Vec<(DefKey, OrderKey, u32)>> {
        let (b_idx, l_idx) = hash_id(owner.0);
        find_slot(&self.owners.banks[b_idx].leaves[l_idx].slots, |s| {
            s.owner.cmp(&owner)
        })
        .ok()?;
        let root = Arc::make_mut(&mut self.owners);
        let bank = Arc::make_mut(&mut root.banks[b_idx]);
        let leaf = Arc::make_mut(&mut bank.leaves[l_idx]);
        let pos = find_slot(&leaf.slots, |s| s.owner.cmp(&owner)).ok()?;
        Some(leaf.slots.remove(pos).records)
    }

    fn owner_put(&mut self, owner: OwnerId, records: Vec<(DefKey, OrderKey, u32)>) {
        let (b_idx, l_idx) = hash_id(owner.0);
        let root = Arc::make_mut(&mut self.owners);
        let bank = Arc::make_mut(&mut root.banks[b_idx]);
        let leaf = Arc::make_mut(&mut bank.leaves[l_idx]);
        match find_slot(&leaf.slots, |s| s.owner.cmp(&owner)) {
            Ok(pos) => leaf.slots[pos].records = records,
            Err(ins) => leaf.slots.insert(ins, OwnerSlot { owner, records }),
        }
    }

    /// Look up the [`OrderKey`] of the tile of `owner` in `O(1)`.
    #[must_use]
    pub fn owner_order(&self, owner: OwnerId) -> Option<&OrderKey> {
        let (b_idx, l_idx) = hash_id(owner.0);
        let leaf = &self.orders.banks[b_idx].leaves[l_idx];
        let pos = find_slot(&leaf.slots, |s| s.owner.cmp(&owner)).ok()?;
        Some(&leaf.slots[pos].order_key)
    }

    /// Record the [`OrderKey`] of the tile of a created (or re-keyed) `owner`.
    pub fn put_owner_order(&mut self, owner: OwnerId, order_key: OrderKey) {
        let (b_idx, l_idx) = hash_id(owner.0);
        let root = Arc::make_mut(&mut self.orders);
        let bank = Arc::make_mut(&mut root.banks[b_idx]);
        let leaf = Arc::make_mut(&mut bank.leaves[l_idx]);
        match find_slot(&leaf.slots, |s| s.owner.cmp(&owner)) {
            Ok(pos) => leaf.slots[pos].order_key = order_key,
            Err(ins) => leaf.slots.insert(ins, OrderSlot { owner, order_key }),
        }
    }

    /// Drop the [`OrderKey`] of the tile of a removed `owner`.
    pub fn drop_owner_order(&mut self, owner: OwnerId) {
        let (b_idx, l_idx) = hash_id(owner.0);
        if find_slot(&self.orders.banks[b_idx].leaves[l_idx].slots, |s| {
            s.owner.cmp(&owner)
        })
        .is_err()
        {
            return;
        }
        let root = Arc::make_mut(&mut self.orders);
        let bank = Arc::make_mut(&mut root.banks[b_idx]);
        let leaf = Arc::make_mut(&mut bank.leaves[l_idx]);
        if let Ok(pos) = find_slot(&leaf.slots, |s| s.owner.cmp(&owner)) {
            leaf.slots.remove(pos);
        }
    }

    fn host_take(&mut self, host: HostId) -> Option<Vec<DefKey>> {
        let (b_idx, l_idx) = hash_id(host.0);
        find_slot(&self.hosts.banks[b_idx].leaves[l_idx].slots, |s| {
            s.host.cmp(&host)
        })
        .ok()?;
        let root = Arc::make_mut(&mut self.hosts);
        let bank = Arc::make_mut(&mut root.banks[b_idx]);
        let leaf = Arc::make_mut(&mut bank.leaves[l_idx]);
        let pos = find_slot(&leaf.slots, |s| s.host.cmp(&host)).ok()?;
        Some(leaf.slots.remove(pos).probes)
    }

    fn host_put(&mut self, host: HostId, order_key: OrderKey, probes: Vec<DefKey>) {
        let (b_idx, l_idx) = hash_id(host.0);
        let root = Arc::make_mut(&mut self.hosts);
        let bank = Arc::make_mut(&mut root.banks[b_idx]);
        let leaf = Arc::make_mut(&mut bank.leaves[l_idx]);
        match find_slot(&leaf.slots, |s| s.host.cmp(&host)) {
            Ok(pos) => {
                leaf.slots[pos].order_key = order_key;
                leaf.slots[pos].probes = probes;
            }
            Err(ins) => leaf.slots.insert(
                ins,
                HostSlot {
                    host,
                    order_key,
                    probes,
                },
            ),
        }
    }

    /// Look up the owning tile [`OrderKey`] of `host` in `O(1)`.
    #[must_use]
    pub fn host_order_key(&self, host: HostId) -> Option<&OrderKey> {
        let (b_idx, l_idx) = hash_id(host.0);
        let leaf = &self.hosts.banks[b_idx].leaves[l_idx];
        let pos = find_slot(&leaf.slots, |s| s.host.cmp(&host)).ok()?;
        Some(&leaf.slots[pos].order_key)
    }

    /// Update the owning tile [`OrderKey`] of an untouched reused `host` when its tile moved.
    pub fn update_host_order(&mut self, host: HostId, order_key: &OrderKey) {
        let (b_idx, l_idx) = hash_id(host.0);
        let needs_update = find_slot(&self.hosts.banks[b_idx].leaves[l_idx].slots, |s| {
            s.host.cmp(&host)
        })
        .is_ok_and(|pos| self.hosts.banks[b_idx].leaves[l_idx].slots[pos].order_key != *order_key);
        if needs_update {
            let root = Arc::make_mut(&mut self.hosts);
            let bank = Arc::make_mut(&mut root.banks[b_idx]);
            let leaf = Arc::make_mut(&mut bank.leaves[l_idx]);
            if let Ok(pos) = find_slot(&leaf.slots, |s| s.host.cmp(&host)) {
                leaf.slots[pos].order_key = order_key.clone();
            }
        }
    }

    /// Query the winning link reference definition for `label` (`O(1)` shard + local binary search).
    pub fn resolve_link(&self, normalized_label: &str) -> Option<ResolvedRef> {
        let slot = self.def_slot_parts(0, normalized_label)?;
        let (_, cand) = slot.candidates.first()?;
        Some(ResolvedRef {
            owner: cand.owner,
            label: normalized_label.to_string(),
            destination: cand.destination.clone(),
            title: cand.title.clone(),
        })
    }

    /// What `key` names: the destination and title of the winning
    /// definition of a link reference, and for a footnote that it is
    /// defined.
    pub fn winner(&self, key: &DefKey) -> Option<(&str, Option<&str>)> {
        let (_, found) = self.def_slot(key)?.candidates.first()?;
        Some((found.destination.as_str(), found.title.as_deref()))
    }

    /// Withdraw all reverse dependency edges owned by `host` when `host` is deleted or reparsed.
    pub fn withdraw_host(&mut self, host: HostId) {
        if let Some(old_probes) = self.host_take(host) {
            for key in old_probes {
                let (kind_mark, text) = key.key_parts();
                let (b_idx, l_idx) = hash_def(kind_mark, text);
                let has_dep = find_slot(&self.defs.banks[b_idx].leaves[l_idx].slots, |s| {
                    s.key.key_parts().cmp(&(kind_mark, text))
                })
                .is_ok_and(|pos| {
                    self.defs.banks[b_idx].leaves[l_idx].slots[pos]
                        .dependents
                        .binary_search(&host)
                        .is_ok()
                });
                if has_dep {
                    let slot = self.def_slot_or_insert_mut(&key);
                    if let Ok(d_pos) = slot.dependents.binary_search(&host) {
                        slot.dependents.remove(d_pos);
                    }
                    self.prune_def_slot_if_vacant(&key);
                }
            }
        }
    }

    /// Record all `DefKey`s probed (both hits and misses) during inline parsing of `host`.
    pub fn record_host_probes(&mut self, host: HostId, order_key: OrderKey, probes: Vec<DefKey>) {
        self.withdraw_host(host);
        if probes.is_empty() {
            return;
        }
        for key in &probes {
            let slot = self.def_slot_or_insert_mut(key);
            if let Err(ins) = slot.dependents.binary_search(&host) {
                slot.dependents.insert(ins, host);
            }
        }
        self.host_put(host, order_key, probes);
    }

    /// Atomically apply owner definition withdrawals and additions, returning affected remote hosts.
    pub fn update_batch(
        &mut self,
        removed_owners: &[OwnerId],
        added_owners: &[(OwnerId, OrderKey, Vec<DefRecord>)],
    ) -> IndexOutcome {
        let mut prior_list: Vec<(DefKey, Option<Candidate>)> = Vec::new();
        let mut mutation_count = 0usize;

        let note_prior =
            |idx_ref: &Self, prior_list: &mut Vec<(DefKey, Option<Candidate>)>, key: &DefKey| {
                if let Err(ins) = find_slot(prior_list, |(k, _)| k.cmp(key)) {
                    let cur = idx_ref
                        .def_slot(key)
                        .and_then(|s| s.candidates.first().map(|(_, c)| c.clone()));
                    prior_list.insert(ins, (key.clone(), cur));
                }
            };

        for &owner in removed_owners {
            if let Some(records) = self.owner_take(owner) {
                for (key, ord_key, local_ord) in records {
                    note_prior(self, &mut prior_list, &key);
                    let ord_pair = (ord_key, local_ord);
                    let slot = self.def_slot_or_insert_mut(&key);
                    if let Ok(pos) = find_slot(&slot.candidates, |(o, _)| o.cmp(&ord_pair)) {
                        slot.candidates.remove(pos);
                        mutation_count += 1;
                    }
                    self.prune_def_slot_if_vacant(&key);
                }
            }
        }

        for (owner, ord_key, records) in added_owners {
            if records.is_empty() {
                continue;
            }
            let mut stored = Vec::with_capacity(records.len());
            for rec in records {
                note_prior(self, &mut prior_list, &rec.key);
                let ord_pair = (ord_key.clone(), rec.local_ord);
                let cand = Candidate {
                    owner: *owner,
                    destination: rec.destination.clone(),
                    title: rec.title.clone(),
                };
                let slot = self.def_slot_or_insert_mut(&rec.key);
                match find_slot(&slot.candidates, |(o, _)| o.cmp(&ord_pair)) {
                    Ok(pos) => slot.candidates[pos].1 = cand,
                    Err(ins) => slot.candidates.insert(ins, (ord_pair, cand)),
                }
                mutation_count += 1;
                stored.push((rec.key.clone(), ord_key.clone(), rec.local_ord));
            }
            self.owner_put(*owner, stored);
        }

        let mut presence_hosts = BTreeSet::new();
        let mut value_hosts = BTreeSet::new();

        for (key, old_win) in &prior_list {
            let slot_opt = self.def_slot(key);
            let new_win = slot_opt.and_then(|s| s.candidates.first().map(|(_, c)| c));

            match (old_win.as_ref(), new_win) {
                (None, None) => {}
                (None, Some(_)) | (Some(_), None) => {
                    if let Some(slot) = slot_opt {
                        presence_hosts.extend(slot.dependents.iter().copied());
                    }
                }
                (Some(a), Some(b)) => {
                    if a.destination != b.destination || a.title != b.title || a.owner != b.owner {
                        if let Some(slot) = slot_opt {
                            value_hosts.extend(slot.dependents.iter().copied());
                        }
                    }
                }
            }
        }

        IndexOutcome {
            presence_hosts,
            value_hosts,
            touched_key_count: prior_list.len(),
            mutation_count,
        }
    }
}
