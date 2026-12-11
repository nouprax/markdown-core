//! Live 256-byte topological [`PhaseTable`] compiled from active [`ElementSpec`]s.

use super::probe::{ByteMask, ElementSpec};
use crate::contract::{Feature, Phase, ProfileError, ProfileId, RuleId};
use std::collections::{BTreeMap, BTreeSet};

/// Optional rule-order override supplied when building a custom dialect profile.
#[derive(Clone, Debug, Default)]
pub struct RuleOrderOverride {
    pub id: RuleId,
    pub extra_before: Vec<RuleId>,
    pub extra_after: Vec<RuleId>,
    pub extra_requires: Vec<RuleId>,
}

#[derive(Clone, Debug)]
struct PhaseBucket {
    specs: Box<[ElementSpec]>,
    per_byte: Box<[[u16; 24]; 256]>,
    per_byte_len: [u8; 256],
    overflow: Option<Box<[Vec<u16>]>>,
}

impl Default for PhaseBucket {
    fn default() -> Self {
        Self {
            specs: Box::new([]),
            per_byte: Box::new([[0u16; 24]; 256]),
            per_byte_len: [0u8; 256],
            overflow: None,
        }
    }
}

impl PhaseBucket {
    #[allow(clippy::cast_possible_truncation)]
    fn from_sorted(sorted: Vec<ElementSpec>) -> Self {
        let mut per_byte = Box::new([[0u16; 24]; 256]);
        let mut per_byte_len = [0u8; 256];
        let mut need_overflow = false;

        for code in 0usize..256 {
            let byte = code as u8;
            let mut count = 0usize;
            for (idx, spec) in sorted.iter().enumerate() {
                if spec.starts.has(byte) {
                    if count < 24 {
                        per_byte[code][count] = idx as u16;
                    } else {
                        need_overflow = true;
                    }
                    count += 1;
                }
            }
            per_byte_len[code] = count.min(24) as u8;
        }

        let overflow = if need_overflow {
            let mut vecs: Vec<Vec<u16>> = (0..256).map(|_| Vec::new()).collect();
            for (code, slot) in vecs.iter_mut().enumerate() {
                let byte = code as u8;
                for (idx, spec) in sorted.iter().enumerate() {
                    if spec.starts.has(byte) {
                        slot.push(idx as u16);
                    }
                }
            }
            Some(vecs.into_boxed_slice())
        } else {
            None
        };

        Self {
            specs: sorted.into_boxed_slice(),
            per_byte,
            per_byte_len,
            overflow,
        }
    }

    #[inline]
    fn candidates_at(&self, byte: u8) -> &[u16] {
        let idx = byte as usize;
        if let Some(ov) = &self.overflow {
            &ov[idx]
        } else {
            let len = self.per_byte_len[idx] as usize;
            &self.per_byte[idx][..len]
        }
    }
}

/// Live 8-phase × 256-byte topological rule dispatch table.
#[derive(Clone, Debug)]
pub struct PhaseTable {
    id: ProfileId,
    features_mask: u64,
    phases: [PhaseBucket; 8],
    fast_specs: Box<[Option<ElementSpec>]>,
    upper_specs: Box<[(RuleId, ElementSpec)]>,
    inline_stop_mask: ByteMask,
    bra_ctx_dep_mask: ByteMask,
    prose_fallback: Option<RuleId>,
    blank_line_rule: Option<RuleId>,
    tail_space_break_rule: Option<RuleId>,
    post_text_rule: Option<RuleId>,
}

const fn phase_slot(phase: Phase) -> usize {
    match phase {
        Phase::Envelope => 0,
        Phase::Container => 1,
        Phase::FlowLeaf => 2,
        Phase::ContentDef => 3,
        Phase::InlineLexical => 4,
        Phase::Bracket => 5,
        Phase::Delimiter => 6,
        Phase::PostText => 7,
    }
}

pub const fn feature_bit(feature: Feature) -> u64 {
    1u64 << (feature.code() as u32)
}

pub fn features_to_mask(features: &[Feature]) -> u64 {
    let mut mask = 0u64;
    for &feat in features {
        mask |= feature_bit(feat);
    }
    mask
}

pub const fn all_features_mask() -> u64 {
    let mut mask = 0u64;
    let mut idx = 0usize;
    while idx < Feature::ALL.len() {
        mask |= feature_bit(Feature::ALL[idx]);
        idx += 1;
    }
    mask
}

impl PhaseTable {
    /// Compile and validate `specs` under `features_mask` and `disabled_rules`.
    ///
    /// # Errors
    ///
    /// Returns [`ProfileError`] on missing required features/rules, duplicate
    /// [`RuleId`]s, ordering loops, or unordered starter-byte collisions.
    pub fn compile(
        specs: &[ElementSpec],
        features_mask: u64,
        disabled_rules: &[RuleId],
    ) -> Result<Self, ProfileError> {
        Self::compile_with_overrides(specs, features_mask, disabled_rules, &[])
    }

    /// Compile and validate `specs` with optional topological rule-order overrides.
    ///
    /// # Errors
    ///
    /// Returns [`ProfileError`] on validation failure.
    pub fn compile_with_overrides(
        specs: &[ElementSpec],
        features_mask: u64,
        disabled_rules: &[RuleId],
        overrides: &[RuleOrderOverride],
    ) -> Result<Self, ProfileError> {
        for feat in Feature::ALL {
            if (features_mask & feature_bit(feat)) != 0 {
                for &req in feat.requires() {
                    if (features_mask & feature_bit(req)) == 0 {
                        return Err(ProfileError::AbsentFeature {
                            feature: feat,
                            absent: req,
                        });
                    }
                }
            }
        }

        let mut seen = BTreeSet::new();
        for spec in specs {
            if !seen.insert(spec.id) {
                return Err(ProfileError::DuplicateRule(spec.id));
            }
        }

        let disabled: BTreeSet<RuleId> = disabled_rules.iter().copied().collect();
        let mut ov_map: BTreeMap<RuleId, &RuleOrderOverride> = BTreeMap::new();
        for ov in overrides {
            ov_map.insert(ov.id, ov);
        }

        let active: Vec<ElementSpec> = specs
            .iter()
            .copied()
            .filter(|spec| {
                !disabled.contains(&spec.id)
                    && spec
                        .feature
                        .is_none_or(|feat| (features_mask & feature_bit(feat)) != 0)
            })
            .collect();

        let active_ids: BTreeSet<RuleId> = active.iter().map(|s| s.id).collect();
        for spec in &active {
            for &req in spec.requires {
                if !active_ids.contains(&req) {
                    return Err(ProfileError::AbsentRequired {
                        rule: spec.id,
                        absent: req,
                    });
                }
            }
            if let Some(ov) = ov_map.get(&spec.id) {
                for &req in &ov.extra_requires {
                    if !active_ids.contains(&req) {
                        return Err(ProfileError::AbsentRequired {
                            rule: spec.id,
                            absent: req,
                        });
                    }
                }
            }
        }

        let mut per_phase: [Vec<ElementSpec>; 8] = Default::default();
        for spec in active {
            per_phase[phase_slot(spec.phase)].push(spec);
        }

        let mut phases: [PhaseBucket; 8] = Default::default();
        let mut fast_specs = vec![None; 128].into_boxed_slice();
        let mut upper_specs = Vec::new();

        for phase in Phase::ALL {
            let slot = phase_slot(phase);
            let sorted = topo_sort_phase(phase, core::mem::take(&mut per_phase[slot]), &ov_map)?;
            for &spec in &sorted {
                if (spec.id.0 as usize) < fast_specs.len() {
                    fast_specs[spec.id.0 as usize] = Some(spec);
                } else {
                    upper_specs.push((spec.id, spec));
                }
            }
            phases[slot] = PhaseBucket::from_sorted(sorted);
        }
        upper_specs.sort_by_key(|(id, _)| *id);

        let mut inline_stop_mask = ByteMask::of(b"\r\n\\");
        let mut bra_ctx_dep_mask = ByteMask::NONE;
        let mut tail_space_break_rule = None;
        for phase in [Phase::InlineLexical, Phase::Bracket, Phase::Delimiter] {
            for spec in &phases[phase_slot(phase)].specs {
                inline_stop_mask = inline_stop_mask.union(spec.starts);
                if let Some(ih) = spec.inline {
                    bra_ctx_dep_mask = bra_ctx_dep_mask.union(ih.depends_on_bra_ctx_bytes);
                    if ih.is_tail_space_break && tail_space_break_rule.is_none() {
                        tail_space_break_rule = Some(spec.id);
                    }
                }
            }
        }

        let flow_specs = &phases[phase_slot(Phase::FlowLeaf)].specs;
        let prose_fallback = flow_specs
            .iter()
            .rfind(|spec| spec.block.is_some_and(|b| b.is_prose_fallback))
            .map(|spec| spec.id);
        let blank_line_rule = flow_specs
            .iter()
            .find(|spec| spec.block.is_some_and(|b| b.is_blank_line))
            .map(|spec| spec.id);
        let post_text_rule = phases[phase_slot(Phase::PostText)]
            .specs
            .first()
            .map(|spec| spec.id);

        let id = compute_profile_id(features_mask, &phases, &ov_map);
        Ok(Self {
            id,
            features_mask,
            phases,
            fast_specs,
            upper_specs: upper_specs.into_boxed_slice(),
            inline_stop_mask,
            bra_ctx_dep_mask,
            prose_fallback,
            blank_line_rule,
            tail_space_break_rule,
            post_text_rule,
        })
    }

    pub const fn id(&self) -> ProfileId {
        self.id
    }

    pub const fn features_mask(&self) -> u64 {
        self.features_mask
    }

    #[inline]
    pub const fn has_feature(&self, feature: Feature) -> bool {
        (self.features_mask & feature_bit(feature)) != 0
    }

    #[inline]
    pub fn has_rule(&self, id: RuleId) -> bool {
        self.spec_of(id).is_some()
    }

    #[inline]
    pub fn spec_of(&self, id: RuleId) -> Option<&ElementSpec> {
        let idx = id.0 as usize;
        if idx < self.fast_specs.len() {
            self.fast_specs[idx].as_ref()
        } else {
            let pos = self.upper_specs.partition_point(|(k, _)| *k < id);
            self.upper_specs
                .get(pos)
                .filter(|(k, _)| *k == id)
                .map(|(_, spec)| spec)
        }
    }

    #[inline]
    pub fn rules_in(&self, phase: Phase) -> &[ElementSpec] {
        &self.phases[phase_slot(phase)].specs
    }

    #[inline]
    pub fn candidates_at(&self, phase: Phase, byte: u8) -> (&[ElementSpec], &[u16]) {
        let bucket = &self.phases[phase_slot(phase)];
        (&bucket.specs, bucket.candidates_at(byte))
    }

    #[inline]
    pub const fn inline_stop_mask(&self) -> ByteMask {
        self.inline_stop_mask
    }

    #[inline]
    pub const fn bra_ctx_dep_mask(&self) -> ByteMask {
        self.bra_ctx_dep_mask
    }

    #[inline]
    pub const fn prose_fallback_rule(&self) -> Option<RuleId> {
        self.prose_fallback
    }

    #[inline]
    pub const fn blank_line_rule(&self) -> Option<RuleId> {
        self.blank_line_rule
    }

    #[inline]
    pub const fn tail_space_break_rule(&self) -> Option<RuleId> {
        self.tail_space_break_rule
    }

    #[inline]
    pub const fn post_text_rule(&self) -> Option<RuleId> {
        self.post_text_rule
    }

    #[inline]
    pub fn is_prose_fallback(&self, rule: RuleId) -> bool {
        self.prose_fallback == Some(rule)
    }
}

fn topo_sort_phase(
    phase: Phase,
    specs: Vec<ElementSpec>,
    ov_map: &BTreeMap<RuleId, &RuleOrderOverride>,
) -> Result<Vec<ElementSpec>, ProfileError> {
    if specs.is_empty() {
        return Ok(Vec::new());
    }
    let per_id: BTreeMap<RuleId, ElementSpec> = specs.into_iter().map(|s| (s.id, s)).collect();
    let all_ids: Vec<RuleId> = per_id.iter().map(|(&id, _)| id).collect();
    let mut out_set: BTreeMap<RuleId, BTreeSet<RuleId>> =
        all_ids.iter().map(|&id| (id, BTreeSet::new())).collect();
    let mut in_count: BTreeMap<RuleId, usize> = all_ids.iter().map(|&id| (id, 0)).collect();

    let mut link = |earlier: RuleId, later: RuleId| {
        if earlier != later && per_id.contains_key(&earlier) && per_id.contains_key(&later) {
            let inserted = out_set.entry(earlier).or_default().insert(later);
            if inserted {
                *in_count.entry(later).or_default() += 1;
            }
        }
    };

    for (&id, spec) in &per_id {
        for &later in spec.before {
            link(id, later);
        }
        for &earlier in spec.after {
            link(earlier, id);
        }
        if let Some(ov) = ov_map.get(&id) {
            for &later in &ov.extra_before {
                link(id, later);
            }
            for &earlier in &ov.extra_after {
                link(earlier, id);
            }
        }
    }

    let mut open_ids: BTreeSet<RuleId> = in_count
        .iter()
        .filter_map(|(&id, &count)| (count == 0).then_some(id))
        .collect();
    let mut order = Vec::with_capacity(per_id.len());
    while let Some(id) = open_ids.pop_first() {
        order.push(id);
        if let Some(nexts) = out_set.get(&id) {
            for &next in nexts {
                let count = in_count.entry(next).or_default();
                *count -= 1;
                if *count == 0 {
                    open_ids.insert(next);
                }
            }
        }
    }

    if order.len() != per_id.len() {
        return Err(ProfileError::OrderLoop(phase));
    }

    let mut reachable: BTreeMap<RuleId, BTreeSet<RuleId>> = BTreeMap::new();
    for &id in order.iter().rev() {
        let mut set = BTreeSet::new();
        if let Some(nexts) = out_set.get(&id) {
            for &next in nexts {
                set.insert(next);
                if let Some(sub) = reachable.get(&next) {
                    set.extend(sub.iter().copied());
                }
            }
        }
        reachable.insert(id, set);
    }

    for i in 0..all_ids.len() {
        for k in (i + 1)..all_ids.len() {
            let first = all_ids[i];
            let second = all_ids[k];
            if let Some(byte) = per_id[&first].starts.first_shared(&per_id[&second].starts) {
                let ordered =
                    reachable[&first].contains(&second) || reachable[&second].contains(&first);
                if !ordered {
                    return Err(ProfileError::UnorderedConflict {
                        phase,
                        first,
                        second,
                        byte,
                    });
                }
            }
        }
    }

    Ok(order.into_iter().map(|id| per_id[&id]).collect())
}

#[allow(clippy::cast_possible_truncation)]
fn compute_profile_id(
    features_mask: u64,
    phases: &[PhaseBucket; 8],
    ov_map: &BTreeMap<RuleId, &RuleOrderOverride>,
) -> ProfileId {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    let mix = |acc: &mut u64, val: u64| {
        *acc ^= val;
        *acc = ((u128::from(*acc) * 0x0100_0000_01b3) & u128::from(u64::MAX)) as u64;
    };
    mix(&mut hash, features_mask);
    for phase in Phase::ALL {
        let specs = &phases[phase_slot(phase)].specs;
        mix(&mut hash, phase as u64 + 17);
        mix(&mut hash, specs.len() as u64);
        for spec in specs {
            mix(&mut hash, u64::from(spec.id.0));
            mix(&mut hash, spec.phase as u64 + 3);
            mix(
                &mut hash,
                spec.feature.map_or(0, |f| u64::from(f.code()) + 1),
            );
            for limb in spec.starts.0 {
                mix(&mut hash, limb);
            }
            for dep in spec.before {
                mix(&mut hash, u64::from(dep.0));
            }
            for dep in spec.after {
                mix(&mut hash, u64::from(dep.0));
            }
            if let Some(ov) = ov_map.get(&spec.id) {
                for dep in &ov.extra_before {
                    mix(&mut hash, u64::from(dep.0));
                }
                for dep in &ov.extra_after {
                    mix(&mut hash, u64::from(dep.0));
                }
            }
        }
    }
    ProfileId(hash)
}
