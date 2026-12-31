//! Fixed 16-byte document-order keys (`OrderKey`) and persistent `SumTree`-backed
//! semantic dependency index (`RelationIndex`).
//!
//! Tracks link reference definitions (`[id]: /url`) and footnote definitions (`[^id]:`),
//! selects winners in exact document source order in `O(1)` from `SumTree` root summaries,
//! updates definition slots in `O(log c)` without cardinality branches, and maintains
//! forward/reverse dependency edges (including unresolved misses) per `HostId` and `OwnerId`.

use crate::ast::Bounds;
pub use crate::contract::{DefKey, DefRecord};
use crate::session::{HostId, OwnerId, ResolvedRef};
use crate::sum::{SumTree, TreeItem, TreeStats, View, Visit, Walk};
use std::collections::BTreeSet;
use std::sync::Arc;

const ORDER_STEP: i64 = 1i64 << 24;
const TOP_BIT: u64 = 1u64 << 63;

/// Fixed 16-byte `Copy` document-order key over a signed `i64` head limb and
/// `u64` fractional limb (`2^128` tag space).
///
/// - Open-ended BOF prepends step `head` backward by `-ORDER_STEP` into negative `i64`
///   space (`2^39` consecutive BOF prepends in strict `O(1)` key generation).
/// - Open-ended EOF appends step `head` forward by `+ORDER_STEP` (`2^39` consecutive
///   EOF appends in strict `O(1)` key generation).
/// - Interior insertions bisect `(left, right)` in `u128` space and signal `None`
///   from [`OrderKey::checked_between`] when an adversarial midpoint sequence exhausts
///   all 128 bits, triggering Bender-Cole-Demaine-Farach-Colton local tag-range
///   re-spacing across the minimal enclosing window.
#[derive(Clone, Copy, Debug, Default, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct OrderKey {
    pub head: i64,
    pub low: u64,
}

const _: () = assert!(core::mem::size_of::<OrderKey>() == 16);

impl OrderKey {
    /// Monotonic order-preserving bijection from `OrderKey` to `u128`.
    #[inline]
    #[must_use]
    pub const fn to_u128(self) -> u128 {
        let top = u64::from_ne_bytes(self.head.to_ne_bytes()) ^ TOP_BIT;
        ((top as u128) << 64) | (self.low as u128)
    }

    /// Inverse of [`Self::to_u128`].
    #[inline]
    #[must_use]
    #[allow(clippy::cast_possible_truncation, clippy::cast_possible_wrap)]
    pub const fn from_u128(val: u128) -> Self {
        let top = ((val >> 64) as u64) ^ TOP_BIT;
        Self {
            head: top as i64,
            low: val as u64,
        }
    }

    /// Evenly space `count` strictly increasing keys inside the open `u128` interval
    /// `(lo, hi)`, returning `None` if `(lo, hi)` holds fewer than `count` integers.
    #[must_use]
    pub fn even_in_bounds(lo: u128, hi: u128, count: usize) -> Option<Vec<Self>> {
        if count == 0 {
            return Some(Vec::new());
        }
        let needed = count as u128;
        if hi <= lo || (hi - lo - 1) < needed {
            return None;
        }
        let span = hi - lo;
        let step = span / (needed + 1);
        let mut out = Vec::with_capacity(count);
        for idx in 0..count {
            let ord = (idx as u128) + 1;
            let raw = if step > 1
                && lo
                    .checked_add(step.saturating_mul(ord))
                    .is_some_and(|v| v < hi)
            {
                lo + step * ord
            } else {
                lo + ord
            };
            out.push(Self::from_u128(raw));
        }
        Some(out)
    }

    /// Whether an enclosing `u128` tag interval `(lo, hi)` has enough room for `count`
    /// items under Bender-Cole-Demaine-Farach-Colton `U = N^4` inverse-density threshold
    /// (`hi - lo >= (count + 1)^4`).
    #[inline]
    #[must_use]
    pub const fn window_has_room(lo: u128, hi: u128, count: usize) -> bool {
        if hi <= lo {
            return false;
        }
        let span = hi - lo;
        let base = (count as u128) + 1;
        let Some(sq) = base.checked_mul(base) else {
            return false;
        };
        match sq.checked_mul(sq) {
            Some(fourth) => span >= fourth,
            None => false,
        }
    }

    /// Generate `count` strictly increasing keys between `left` and `right`, returning
    /// `None` when `(left, right)` is exhausted and requires local tag-range re-spacing.
    #[must_use]
    #[allow(clippy::cast_possible_wrap)]
    pub fn checked_between(
        left: Option<Self>,
        right: Option<Self>,
        count: usize,
    ) -> Option<Vec<Self>> {
        if count == 0 {
            return Some(Vec::new());
        }
        match (left, right) {
            (None, None) => Some(
                (0..count)
                    .map(|idx| Self {
                        head: (idx as i64).saturating_mul(ORDER_STEP),
                        low: 0,
                    })
                    .collect(),
            ),
            (Some(l), None) => {
                let total_step = (count as i64).checked_mul(ORDER_STEP);
                if let Some(span) = total_step {
                    if let Some(end_head) = l.head.checked_add(span) {
                        if end_head < i64::MAX - ORDER_STEP {
                            return Some(
                                (0..count)
                                    .map(|idx| Self {
                                        head: l.head + ((idx as i64) + 1) * ORDER_STEP,
                                        low: 0,
                                    })
                                    .collect(),
                            );
                        }
                    }
                }
                Self::even_in_bounds(l.to_u128(), u128::MAX, count)
            }
            (None, Some(r)) => {
                let total_step = (count as i64).checked_mul(ORDER_STEP);
                if let Some(span) = total_step {
                    if let Some(start_head) = r.head.checked_sub(span) {
                        if start_head > i64::MIN + ORDER_STEP {
                            return Some(
                                (0..count)
                                    .map(|idx| Self {
                                        head: r.head - ((count - idx) as i64) * ORDER_STEP,
                                        low: 0,
                                    })
                                    .collect(),
                            );
                        }
                    }
                }
                Self::even_in_bounds(0, r.to_u128(), count)
            }
            (Some(l), Some(r)) => {
                debug_assert!(l < r, "expected left < right OrderKey");
                Self::even_in_bounds(l.to_u128(), r.to_u128(), count)
            }
        }
    }

    /// Generate `count` strictly increasing `OrderKey`s strictly between `left` and `right`
    /// when room remains in `(left, right)`. Callers performing interior splices over
    /// unbounded edit streams should prefer [`Self::checked_between`] with local
    /// tag-range re-spacing.
    #[must_use]
    pub fn between(left: Option<&Self>, right: Option<&Self>, count: usize) -> Vec<Self> {
        Self::checked_between(left.copied(), right.copied(), count)
            .expect("OrderKey gap exhausted without local tag-range re-spacing")
    }
}

/// Read-only lookup trait queried by inline bracket resolution.
pub trait DefLookup: std::fmt::Debug {
    fn has_link(&self, normalized: &str) -> bool;
    fn has_note(&self, normalized: &str) -> bool;
}

/// Candidate stored inside a [`DefSlot`]'s persistent [`SumTree`].
#[derive(Clone, Debug, Eq, PartialEq)]
struct DefCandidate {
    order: (OrderKey, u32),
    owner: OwnerId,
    destination: String,
    title: Option<String>,
    bounds: Bounds,
}

#[derive(Clone, Debug, Default)]
struct CandStats {
    first: Option<Arc<DefCandidate>>,
    last_order: Option<(OrderKey, u32)>,
}

impl TreeStats for CandStats {
    type Flow = ();

    fn combine(&self, right: &Self) -> Self {
        Self {
            first: self.first.clone().or_else(|| right.first.clone()),
            last_order: right.last_order.or(self.last_order),
        }
    }

    fn flow(&self, (): ()) {}
}

#[derive(Clone, Copy, Default)]
struct CandOrder(Option<(OrderKey, u32)>);

impl View<CandStats> for CandOrder {
    fn of(stats: &CandStats, (): ()) -> Self {
        Self(stats.last_order)
    }

    fn then(&self, right: &Self) -> Self {
        Self(right.0.or(self.0))
    }
}

impl TreeItem for DefCandidate {
    type Stats = CandStats;
    type Tag = ();

    fn stats(&self) -> CandStats {
        CandStats {
            first: Some(Arc::new(self.clone())),
            last_order: Some(self.order),
        }
    }
}

/// Dependent inline host stored inside a [`DefSlot`]'s persistent [`SumTree`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct HostDep(HostId);

#[derive(Clone, Copy, Debug, Default)]
struct HostDepStats {
    last_host: Option<HostId>,
}

impl TreeStats for HostDepStats {
    type Flow = ();

    fn combine(&self, right: &Self) -> Self {
        Self {
            last_host: right.last_host.or(self.last_host),
        }
    }

    fn flow(&self, (): ()) {}
}

#[derive(Clone, Copy, Default)]
struct LastHost(Option<HostId>);

impl View<HostDepStats> for LastHost {
    fn of(stats: &HostDepStats, (): ()) -> Self {
        Self(stats.last_host)
    }

    fn then(&self, right: &Self) -> Self {
        Self(right.0.or(self.0))
    }
}

impl TreeItem for HostDep {
    type Stats = HostDepStats;
    type Tag = ();

    fn stats(&self) -> HostDepStats {
        HostDepStats {
            last_host: Some(self.0),
        }
    }
}

fn upsert_candidate(tree: &mut SumTree<DefCandidate>, item: DefCandidate) {
    let aim = item.order;
    let arc = Arc::new(item);
    match tree.seek::<CandOrder>(|view| view.0.is_some_and(|ord| ord >= aim)) {
        None => *tree = SumTree::from_items(&[arc]),
        Some(place) => match place.item.order.cmp(&aim) {
            core::cmp::Ordering::Less => {
                let at = place.index + 1;
                *tree = tree.splice(at, at, &[arc]);
            }
            core::cmp::Ordering::Equal => {
                *tree = tree.splice(place.index, place.index + 1, &[arc]);
            }
            core::cmp::Ordering::Greater => {
                *tree = tree.splice(place.index, place.index, &[arc]);
            }
        },
    }
}

fn remove_candidate(tree: &mut SumTree<DefCandidate>, aim: (OrderKey, u32)) -> bool {
    let Some(place) = tree.seek::<CandOrder>(|view| view.0.is_some_and(|ord| ord >= aim)) else {
        return false;
    };
    if place.item.order != aim {
        return false;
    }
    let idx = place.index;
    *tree = tree.splice(idx, idx + 1, &[]);
    true
}

fn has_host_dep(tree: &SumTree<HostDep>, aim: HostId) -> bool {
    tree.seek::<LastHost>(|view| view.0.is_some_and(|id| id >= aim))
        .is_some_and(|place| place.item.0 == aim)
}

fn insert_host_dep(tree: &mut SumTree<HostDep>, aim: HostId) {
    let arc = Arc::new(HostDep(aim));
    match tree.seek::<LastHost>(|view| view.0.is_some_and(|id| id >= aim)) {
        None => *tree = SumTree::from_items(&[arc]),
        Some(place) => match place.item.0.cmp(&aim) {
            core::cmp::Ordering::Less => {
                let at = place.index + 1;
                *tree = tree.splice(at, at, &[arc]);
            }
            core::cmp::Ordering::Equal => {}
            core::cmp::Ordering::Greater => {
                *tree = tree.splice(place.index, place.index, &[arc]);
            }
        },
    }
}

fn remove_host_dep(tree: &mut SumTree<HostDep>, aim: HostId) {
    if let Some(place) = tree.seek::<LastHost>(|view| view.0.is_some_and(|id| id >= aim)) {
        if place.item.0 == aim {
            let idx = place.index;
            *tree = tree.splice(idx, idx + 1, &[]);
        }
    }
}

fn collect_host_deps(tree: &SumTree<HostDep>, out: &mut BTreeSet<HostId>) {
    tree.walk(0, &mut |visit| match visit {
        Visit::Tree { .. } => Walk::Open,
        Visit::Item { item, .. } => {
            out.insert(item.0);
            Walk::Pass
        }
    });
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

#[derive(Clone, Debug)]
struct DefSlot {
    key: DefKey,
    candidates: SumTree<DefCandidate>,
    dependents: SumTree<HostDep>,
}

impl DefSlot {
    #[inline]
    fn winner_cand(&self) -> Option<&DefCandidate> {
        self.candidates
            .stats()
            .and_then(|stats| stats.first.as_deref())
    }
}

#[derive(Clone, Debug, Default)]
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
struct StoredOwnerDef {
    key: DefKey,
    order_key: OrderKey,
    local_ord: u32,
    destination: String,
    title: Option<String>,
    bounds: Bounds,
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct OwnerSlot {
    owner: OwnerId,
    records: Vec<StoredOwnerDef>,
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
/// Cloning a [`RelationIndex`] across snapshots is `O(1)` (`Arc` increments, zero heap allocations),
/// and mutations copy-on-write touched `64 x 64` leaf shards and persistent `SumTree` spines in `O(log c)`.
#[derive(Debug, Default)]
pub struct RelationIndex {
    defs: Arc<DefRoot>,
    owners: Arc<OwnerRoot>,
    hosts: Arc<HostRoot>,
    /// `OwnerId -> OrderKey` of each tile, written for created, re-spaced, and removed owners alone.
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
            .is_some_and(|slot| !slot.candidates.is_vacant())
    }

    fn has_note(&self, normalized: &str) -> bool {
        self.def_slot_parts(1, normalized)
            .is_some_and(|slot| !slot.candidates.is_vacant())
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

    /// Return a `DefLookup` callback wrapper suitable for [`crate::kernel::probe::DefLookup`].
    #[must_use]
    pub fn has_def(&self, key: &DefKey) -> bool {
        self.def_slot(key)
            .is_some_and(|slot| !slot.candidates.is_vacant())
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
                        candidates: SumTree::default(),
                        dependents: SumTree::default(),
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
            s.candidates.is_vacant() && s.dependents.is_vacant()
        });
        if !needs_prune {
            return;
        }
        let root = Arc::make_mut(&mut self.defs);
        let bank = Arc::make_mut(&mut root.banks[b_idx]);
        let leaf = Arc::make_mut(&mut bank.leaves[l_idx]);
        if let Ok(pos) = find_slot(&leaf.slots, |s| s.key.key_parts().cmp(&(kind_mark, text))) {
            if leaf.slots[pos].candidates.is_vacant() && leaf.slots[pos].dependents.is_vacant() {
                leaf.slots.remove(pos);
            }
        }
    }

    fn owner_take(&mut self, owner: OwnerId) -> Option<Vec<StoredOwnerDef>> {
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

    fn owner_put(&mut self, owner: OwnerId, records: Vec<StoredOwnerDef>) {
        let (b_idx, l_idx) = hash_id(owner.0);
        let root = Arc::make_mut(&mut self.owners);
        let bank = Arc::make_mut(&mut root.banks[b_idx]);
        let leaf = Arc::make_mut(&mut bank.leaves[l_idx]);
        match find_slot(&leaf.slots, |s| s.owner.cmp(&owner)) {
            Ok(pos) => leaf.slots[pos].records = records,
            Err(ins) => leaf.slots.insert(ins, OwnerSlot { owner, records }),
        }
    }

    /// Re-space an untouched surviving owner's definition candidates in `O(d log c)` when
    /// local tag-range re-spacing assigns `new_order` without changing relative document order.
    pub fn refresh_owner_defs(&mut self, owner: OwnerId, new_order: OrderKey) {
        let Some(mut records) = self.owner_take(owner) else {
            return;
        };
        for rec in &mut records {
            let old_pair = (rec.order_key, rec.local_ord);
            rec.order_key = new_order;
            let new_pair = (new_order, rec.local_ord);
            let slot = self.def_slot_or_insert_mut(&rec.key);
            let _ = remove_candidate(&mut slot.candidates, old_pair);
            upsert_candidate(
                &mut slot.candidates,
                DefCandidate {
                    order: new_pair,
                    owner,
                    destination: rec.destination.clone(),
                    title: rec.title.clone(),
                    bounds: rec.bounds,
                },
            );
        }
        self.owner_put(owner, records);
    }

    /// Look up the [`OrderKey`] of the tile of `owner` in `O(1)`.
    #[must_use]
    pub fn owner_order(&self, owner: OwnerId) -> Option<&OrderKey> {
        let (b_idx, l_idx) = hash_id(owner.0);
        let leaf = &self.orders.banks[b_idx].leaves[l_idx];
        let pos = find_slot(&leaf.slots, |s| s.owner.cmp(&owner)).ok()?;
        Some(&leaf.slots[pos].order_key)
    }

    /// Record the [`OrderKey`] of the tile of a created (or re-spaced) `owner`.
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
                leaf.slots[pos].order_key = *order_key;
            }
        }
    }

    /// Query the winning link reference definition for `label` (`O(1)` shard + `O(1)` root summary).
    pub fn resolve_link(&self, normalized_label: &str) -> Option<ResolvedRef> {
        let slot = self.def_slot_parts(0, normalized_label)?;
        let cand = slot.winner_cand()?;
        Some(ResolvedRef {
            owner: cand.owner,
            label: normalized_label.to_string(),
            destination: cand.destination.clone(),
            title: cand.title.clone(),
        })
    }

    /// Query the winning footnote definition owner and relative bounds for `normalized_label` (`O(1)`).
    pub fn resolve_note(&self, normalized_label: &str) -> Option<(OwnerId, Bounds)> {
        let slot = self.def_slot_parts(1, normalized_label)?;
        let cand = slot.winner_cand()?;
        Some((cand.owner, cand.bounds))
    }

    /// Query the winning definition owner and relative bounds for `key` (`O(1)`).
    pub fn winner_owner(&self, key: &DefKey) -> Option<(OwnerId, Bounds)> {
        let cand = self.def_slot(key)?.winner_cand()?;
        Some((cand.owner, cand.bounds))
    }

    /// What `key` names: the destination and title of the winning
    /// definition of a link reference, and for a footnote that it is
    /// defined (`O(1)` from `SumTree` root summary).
    pub fn winner(&self, key: &DefKey) -> Option<(&str, Option<&str>)> {
        let found = self.def_slot(key)?.winner_cand()?;
        Some((found.destination.as_str(), found.title.as_deref()))
    }

    /// All winning definitions `(DefKey, OwnerId, destination, title, rel_bounds)` sorted by key.
    #[must_use]
    pub fn resolved_defs(&self) -> Vec<(DefKey, OwnerId, String, Option<String>, Bounds)> {
        let mut out = Vec::new();
        let mut vacant_bank_ptr: Option<usize> = None;
        for b_idx in 0..SHARD_WIDTH {
            let bank = &self.defs.banks[b_idx];
            let bank_ptr = Arc::as_ptr(bank) as usize;
            if vacant_bank_ptr == Some(bank_ptr) {
                continue;
            }
            let before = out.len();
            let mut vacant_leaf_ptr: Option<usize> = None;
            for l_idx in 0..SHARD_WIDTH {
                let leaf = &bank.leaves[l_idx];
                let leaf_ptr = Arc::as_ptr(leaf) as usize;
                if vacant_leaf_ptr == Some(leaf_ptr) {
                    continue;
                }
                if leaf.slots.is_empty() {
                    if vacant_leaf_ptr.is_none() {
                        vacant_leaf_ptr = Some(leaf_ptr);
                    }
                    continue;
                }
                for slot in &leaf.slots {
                    if let Some(cand) = slot.winner_cand() {
                        out.push((
                            slot.key.clone(),
                            cand.owner,
                            cand.destination.clone(),
                            cand.title.clone(),
                            cand.bounds,
                        ));
                    }
                }
            }
            if out.len() == before && vacant_bank_ptr.is_none() {
                vacant_bank_ptr = Some(bank_ptr);
            }
        }
        out.sort_by(|a, b| a.0.cmp(&b.0));
        out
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
                    has_host_dep(
                        &self.defs.banks[b_idx].leaves[l_idx].slots[pos].dependents,
                        host,
                    )
                });
                if has_dep {
                    let slot = self.def_slot_or_insert_mut(&key);
                    remove_host_dep(&mut slot.dependents, host);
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
            insert_host_dep(&mut slot.dependents, host);
        }
        self.host_put(host, order_key, probes);
    }

    /// Atomically apply owner definition withdrawals and additions, returning affected remote hosts.
    pub fn update_batch(
        &mut self,
        removed_owners: &[OwnerId],
        added_owners: &[(OwnerId, OrderKey, Vec<DefRecord>)],
    ) -> IndexOutcome {
        let mut prior_list: Vec<(DefKey, Option<DefCandidate>)> = Vec::new();
        let mut mutation_count = 0usize;

        let note_prior =
            |idx_ref: &Self, prior_list: &mut Vec<(DefKey, Option<DefCandidate>)>, key: &DefKey| {
                if let Err(ins) = find_slot(prior_list, |(k, _)| k.cmp(key)) {
                    let cur = idx_ref.def_slot(key).and_then(|s| s.winner_cand().cloned());
                    prior_list.insert(ins, (key.clone(), cur));
                }
            };

        for &owner in removed_owners {
            if let Some(records) = self.owner_take(owner) {
                for rec in records {
                    note_prior(self, &mut prior_list, &rec.key);
                    let ord_pair = (rec.order_key, rec.local_ord);
                    let slot = self.def_slot_or_insert_mut(&rec.key);
                    if remove_candidate(&mut slot.candidates, ord_pair) {
                        mutation_count += 1;
                    }
                    self.prune_def_slot_if_vacant(&rec.key);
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
                let ord_pair = (*ord_key, rec.local_ord);
                let cand = DefCandidate {
                    order: ord_pair,
                    owner: *owner,
                    destination: rec.destination.clone(),
                    title: rec.title.clone(),
                    bounds: rec.bounds,
                };
                let slot = self.def_slot_or_insert_mut(&rec.key);
                upsert_candidate(&mut slot.candidates, cand);
                mutation_count += 1;
                stored.push(StoredOwnerDef {
                    key: rec.key.clone(),
                    order_key: *ord_key,
                    local_ord: rec.local_ord,
                    destination: rec.destination.clone(),
                    title: rec.title.clone(),
                    bounds: rec.bounds,
                });
            }
            self.owner_put(*owner, stored);
        }

        let mut presence_hosts = BTreeSet::new();
        let mut value_hosts = BTreeSet::new();

        for (key, old_win) in &prior_list {
            let slot_opt = self.def_slot(key);
            let new_win = slot_opt.and_then(DefSlot::winner_cand);

            match (old_win.as_ref(), new_win) {
                (None, None) => {}
                (None, Some(_)) | (Some(_), None) => {
                    if let Some(slot) = slot_opt {
                        collect_host_deps(&slot.dependents, &mut presence_hosts);
                    }
                }
                (Some(a), Some(b)) => {
                    if a.destination != b.destination || a.title != b.title || a.owner != b.owner {
                        if let Some(slot) = slot_opt {
                            collect_host_deps(&slot.dependents, &mut value_hosts);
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn order_key_bof_eof_and_adversarial_midpoint_respace() {
        let mut list = OrderKey::checked_between(None, None, 4).expect("initial keys");
        assert_eq!(list.len(), 4);
        for pair in list.windows(2) {
            assert!(pair[0] < pair[1]);
        }

        // 1,000 consecutive BOF prepends step into negative i64 space without bisecting low.
        for _ in 0..1000 {
            let first = list[0];
            let next = OrderKey::checked_between(None, Some(first), 1).expect("bof step");
            assert_eq!(next[0].low, 0);
            assert!(next[0] < first);
            list.insert(0, next[0]);
        }

        // 1,000 consecutive EOF appends step into positive i64 space without bisecting low.
        for _ in 0..1000 {
            let tail_ord = *list.last().expect("non-vacant");
            let next = OrderKey::checked_between(Some(tail_ord), None, 1).expect("eof step");
            assert_eq!(next[0].low, 0);
            assert!(tail_ord < next[0]);
            list.push(next[0]);
        }

        // 300 consecutive adversarial midpoint insertions at the exact same interior index,
        // exercising local Bender-Cole-Demaine-Farach-Colton tag-range re-spacing once 128 bits exhaust.
        let mut respaced_count = 0usize;
        let mid_slot = list.len() / 2;
        for _ in 0..300 {
            let left = list[mid_slot];
            let right = list[mid_slot + 1];
            if let Some(inserted) = OrderKey::checked_between(Some(left), Some(right), 1) {
                list.insert(mid_slot + 1, inserted[0]);
            } else {
                respaced_count += 1;
                let mut radius = 1usize;
                let (win_lo, win_hi, bound_lo, bound_hi) = loop {
                    let lo_idx = mid_slot.saturating_sub(radius);
                    let hi_idx = (mid_slot + 1 + radius).min(list.len());
                    let b_lo = if lo_idx == 0 {
                        0
                    } else {
                        list[lo_idx - 1].to_u128()
                    };
                    let b_hi = if hi_idx == list.len() {
                        u128::MAX
                    } else {
                        list[hi_idx].to_u128()
                    };
                    let needed = (hi_idx - lo_idx) + 1;
                    if OrderKey::window_has_room(b_lo, b_hi, needed)
                        || (lo_idx == 0 && hi_idx == list.len())
                    {
                        break (lo_idx, hi_idx, b_lo, b_hi);
                    }
                    radius = radius.saturating_mul(2);
                };
                let needed = (win_hi - win_lo) + 1;
                let fresh =
                    OrderKey::even_in_bounds(bound_lo, bound_hi, needed).expect("window fits");
                list.splice(win_lo..win_hi, fresh);
            }
            for pair in list.windows(2) {
                assert!(pair[0] < pair[1]);
                assert!(pair[0].to_u128() < pair[1].to_u128());
            }
        }
        assert!(
            respaced_count >= 1,
            "300 consecutive halvings at one 128-bit slot must exercise local re-spacing"
        );
    }

    #[test]
    fn sum_tree_def_slot_selects_winner_across_duplicates() {
        let mut index = RelationIndex::default();
        let orders = OrderKey::checked_between(None, None, 200).expect("orders");
        let key = DefKey::LinkRef("shared".to_string());
        let host = HostId(7);
        index.record_host_probes(host, orders[0], vec![key.clone()]);

        let mut added = Vec::new();
        for (idx, ord) in orders.iter().enumerate().rev() {
            added.push((
                OwnerId((idx + 1) as u64),
                *ord,
                vec![DefRecord {
                    local_ord: 0,
                    key: key.clone(),
                    destination: format!("/u{idx}"),
                    title: None,
                    bounds: Bounds::new(0, 5),
                }],
            ));
        }
        let out = index.update_batch(&[], &added);
        assert!(out.presence_hosts.contains(&host));
        assert_eq!(index.winner(&key), Some(("/u0", None)));

        // Delete current winner OwnerId(1) -> next document-order candidate /u1 wins in O(log c).
        let out2 = index.update_batch(&[OwnerId(1)], &[]);
        assert!(out2.value_hosts.contains(&host));
        assert_eq!(index.winner(&key), Some(("/u1", None)));
    }
}
