//! Document-order lexicographic keys (`OrderKey`) and semantic dependency index (`RelationIndex`).
//!
//! Tracks link reference definitions (`[id]: /url`) and footnote definitions (`[^id]:`),
//! selects winners in exact document source order in `O(1)` via `OrderKey`, and maintains
//! forward/reverse dependency edges (including unresolved misses) per `HostId` and `OwnerId`.

use crate::session::{HostId, OwnerId, ResolvedRef};
use std::collections::{BTreeMap, BTreeSet};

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

/// Persistent-cloneable semantic index mapping definitions to winners and dependent inline hosts.
#[derive(Debug, Default)]
pub struct RelationIndex {
    candidates: BTreeMap<DefKey, BTreeMap<(OrderKey, u32), Candidate>>,
    dependents: BTreeMap<DefKey, BTreeSet<HostId>>,
    owner_defs: BTreeMap<OwnerId, Vec<(DefKey, OrderKey, u32)>>,
    host_probes: BTreeMap<HostId, Vec<DefKey>>,
}

impl Clone for RelationIndex {
    fn clone(&self) -> Self {
        let mut candidates = BTreeMap::new();
        for (k, inner) in &self.candidates {
            let mut next_inner = BTreeMap::new();
            for (ord, cand) in inner {
                next_inner.insert(ord.clone(), cand.clone());
            }
            candidates.insert(k.clone(), next_inner);
        }

        let mut dependents = BTreeMap::new();
        for (k, hosts) in &self.dependents {
            let mut next_hosts = BTreeSet::new();
            for &hid in hosts {
                next_hosts.insert(hid);
            }
            dependents.insert(k.clone(), next_hosts);
        }

        let mut owner_defs = BTreeMap::new();
        for (&oid, list) in &self.owner_defs {
            owner_defs.insert(oid, list.clone());
        }

        let mut host_probes = BTreeMap::new();
        for (&hid, list) in &self.host_probes {
            host_probes.insert(hid, list.clone());
        }

        Self {
            candidates,
            dependents,
            owner_defs,
            host_probes,
        }
    }
}

impl DefLookup for RelationIndex {
    fn has_link(&self, normalized: &str) -> bool {
        self.candidates
            .get(&DefKey::LinkRef(normalized.to_string()))
            .is_some_and(|map| !map.is_empty())
    }

    fn has_note(&self, normalized: &str) -> bool {
        self.candidates
            .get(&DefKey::Footnote(normalized.to_string()))
            .is_some_and(|map| !map.is_empty())
    }
}

impl RelationIndex {
    /// Query the winning link reference definition for `label` (`O(log D)`).
    pub fn resolve_link(&self, normalized_label: &str) -> Option<ResolvedRef> {
        let key = DefKey::LinkRef(normalized_label.to_string());
        let map = self.candidates.get(&key)?;
        let (_, cand) = map.first_key_value()?;
        Some(ResolvedRef {
            owner: cand.owner,
            label: normalized_label.to_string(),
            destination: cand.destination.clone(),
            title: cand.title.clone(),
        })
    }

    /// Withdraw all reverse dependency edges owned by `host` when `host` is deleted or reparsed.
    pub fn withdraw_host(&mut self, host: HostId) {
        if let Some(old_probes) = self.host_probes.remove(&host) {
            for key in old_probes {
                let set = self.dependents.entry(key.clone()).or_default();
                set.remove(&host);
                if set.is_empty() {
                    self.dependents.remove(&key);
                }
            }
        }
    }

    /// Record all `DefKey`s probed (both hits and misses) during inline parsing of `host`.
    pub fn record_host_probes(&mut self, host: HostId, probes: Vec<DefKey>) {
        self.withdraw_host(host);
        if probes.is_empty() {
            return;
        }
        for key in &probes {
            self.dependents.entry(key.clone()).or_default().insert(host);
        }
        self.host_probes.insert(host, probes);
    }

    /// Atomically apply owner definition withdrawals and additions, returning affected remote hosts.
    pub fn update_batch(
        &mut self,
        removed_owners: &[OwnerId],
        added_owners: &[(OwnerId, OrderKey, Vec<DefRecord>)],
    ) -> IndexOutcome {
        let mut touched_set: BTreeSet<DefKey> = BTreeSet::new();
        let mut prior_winners: BTreeMap<DefKey, Option<Candidate>> = BTreeMap::new();
        let mut mutation_count = 0usize;

        for &owner in removed_owners {
            if let Some(entries) = self.owner_defs.remove(&owner) {
                for (key, ord_key, local_ord) in entries {
                    if !touched_set.contains(&key) {
                        let cur = self
                            .candidates
                            .get(&key)
                            .and_then(|m| m.first_key_value().map(|(_, c)| c.clone()));
                        prior_winners.insert(key.clone(), cur);
                        touched_set.insert(key.clone());
                    }
                    let map = self.candidates.entry(key.clone()).or_default();
                    if map.remove(&(ord_key, local_ord)).is_some() {
                        mutation_count += 1;
                    }
                    if map.is_empty() {
                        self.candidates.remove(&key);
                    }
                }
            }
        }

        for (owner, ord_key, records) in added_owners {
            if records.is_empty() {
                continue;
            }
            let mut stored = Vec::with_capacity(records.len());
            for rec in records {
                if !touched_set.contains(&rec.key) {
                    let cur = self
                        .candidates
                        .get(&rec.key)
                        .and_then(|m| m.first_key_value().map(|(_, c)| c.clone()));
                    prior_winners.insert(rec.key.clone(), cur);
                    touched_set.insert(rec.key.clone());
                }
                self.candidates.entry(rec.key.clone()).or_default().insert(
                    (ord_key.clone(), rec.local_ord),
                    Candidate {
                        owner: *owner,
                        destination: rec.destination.clone(),
                        title: rec.title.clone(),
                    },
                );
                mutation_count += 1;
                stored.push((rec.key.clone(), ord_key.clone(), rec.local_ord));
            }
            self.owner_defs.insert(*owner, stored);
        }

        let mut presence_hosts = BTreeSet::new();
        let mut value_hosts = BTreeSet::new();

        for key in &touched_set {
            let old_win = prior_winners.get(key).cloned().unwrap_or(None);
            let new_win = self
                .candidates
                .get(key)
                .and_then(|m| m.first_key_value().map(|(_, c)| c.clone()));

            match (old_win, new_win) {
                (None, None) => {}
                (None, Some(_)) | (Some(_), None) => {
                    if let Some(hosts) = self.dependents.get(key) {
                        presence_hosts.extend(hosts.iter().copied());
                    }
                }
                (Some(a), Some(b)) => {
                    if a.destination != b.destination || a.title != b.title || a.owner != b.owner {
                        if let Some(hosts) = self.dependents.get(key) {
                            value_hosts.extend(hosts.iter().copied());
                        }
                    }
                }
            }
        }

        IndexOutcome {
            presence_hosts,
            value_hosts,
            touched_key_count: touched_set.len(),
            mutation_count,
        }
    }
}
