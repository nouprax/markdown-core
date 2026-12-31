//! Dialect profile compilation, feature switches, order validation,
//! and custom rule registration backed directly by live [`PhaseTable`].

use crate::ast::{Bounds, Kind, Node};
pub use crate::contract::{
    Base, CustomInlineFn, CustomInlineMatch, ElemState, Feature, Miss, Phase, ProfileError,
    ProfileId, RecTag, RuleId,
};
use crate::element::ALL_ELEMENTS;
use crate::kernel::probe::{
    ByteMask, ElementSpec, InlineHooks, InlineOutcome, InlineProbe, LowerView, SemanticHooks,
};
use crate::kernel::table::{feature_bit, PhaseTable, RuleOrderOverride};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

#[allow(clippy::cast_possible_truncation)]
const ALL_BYTES: [u8; 256] = {
    let mut table = [0u8; 256];
    let mut idx = 0usize;
    while idx < 256 {
        table[idx] = idx as u8;
        idx += 1;
    }
    table
};

/// Enabled feature mask of a [`DialectProfile`].
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub struct FeatureSet {
    enabled: BTreeSet<Feature>,
}

impl FeatureSet {
    /// Canonical Markdown Core feature set (all dialect modules enabled).
    pub fn core() -> Self {
        Self {
            enabled: Feature::ALL.into_iter().collect(),
        }
    }

    /// Strict `CommonMark` 0.31.2 baseline with all optional extensions disabled.
    pub fn commonmark() -> Self {
        Self {
            enabled: BTreeSet::new(),
        }
    }

    /// Check whether `feature` is active.
    pub fn contains(&self, feature: Feature) -> bool {
        self.enabled.contains(&feature)
    }

    /// Enable `feature`.
    pub fn insert(&mut self, feature: Feature) {
        self.enabled.insert(feature);
    }

    /// Disable `feature`.
    pub fn remove(&mut self, feature: Feature) {
        self.enabled.remove(&feature);
    }

    /// No feature.
    pub fn none() -> Self {
        Self::commonmark()
    }

    /// The features of `base`.
    pub fn of(base: Base) -> Self {
        match base {
            Base::Core => Self::core(),
            Base::CommonMark => Self::commonmark(),
        }
    }

    /// The enabled features, in the order of their codes.
    pub fn iter(&self) -> impl Iterator<Item = Feature> + '_ {
        self.enabled.iter().copied()
    }

    pub(crate) fn to_mask(&self) -> u64 {
        let mut mask = 0u64;
        for feat in self.iter() {
            mask |= feature_bit(feat);
        }
        mask
    }

    /// Each enabled feature has the features it requires.
    fn check(&self) -> Result<(), ProfileError> {
        for feature in self.iter() {
            if let Some(absent) = feature
                .requires()
                .iter()
                .find(|required| !self.contains(**required))
            {
                return Err(ProfileError::AbsentFeature {
                    feature,
                    absent: *absent,
                });
            }
        }
        Ok(())
    }
}

impl FromIterator<Feature> for FeatureSet {
    fn from_iter<T: IntoIterator<Item = Feature>>(features: T) -> Self {
        Self {
            enabled: features.into_iter().collect(),
        }
    }
}

/// A profile as a host names it: a base, and the features to add to it and
/// to take from it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ProfileChoice {
    pub base: Base,
    /// Added to the base.
    pub enable: FeatureSet,
    /// Removed from the base.
    pub disable: FeatureSet,
}

impl ProfileChoice {
    /// `base` as it is.
    pub fn of(base: Base) -> Self {
        Self {
            base,
            enable: FeatureSet::none(),
            disable: FeatureSet::none(),
        }
    }

    /// The choice read from the codes of a base and of two feature lists.
    ///
    /// # Errors
    ///
    /// [`ProfileError::UnknownBase`] or [`ProfileError::UnknownFeature`]
    /// for a code that names none.
    pub fn from_codes(base: u8, enable: &[u16], disable: &[u16]) -> Result<Self, ProfileError> {
        let base = Base::from_code(base).ok_or(ProfileError::UnknownBase(base))?;
        let read = |codes: &[u16]| {
            codes
                .iter()
                .map(|code| Feature::from_code(*code).ok_or(ProfileError::UnknownFeature(*code)))
                .collect::<Result<FeatureSet, ProfileError>>()
        };
        Ok(Self {
            base,
            enable: read(enable)?,
            disable: read(disable)?,
        })
    }

    /// The features the choice leaves enabled.
    ///
    /// # Errors
    ///
    /// [`ProfileError::ContradictedFeature`] for a feature both enabled and
    /// disabled, and [`ProfileError::AbsentFeature`] for an enabled feature
    /// whose required feature is not.
    pub fn features(&self) -> Result<FeatureSet, ProfileError> {
        if let Some(feature) = self.enable.iter().find(|one| self.disable.contains(*one)) {
            return Err(ProfileError::ContradictedFeature(feature));
        }
        let mut features = FeatureSet::of(self.base);
        for feature in self.enable.iter() {
            features.insert(feature);
        }
        for feature in self.disable.iter() {
            features.remove(feature);
        }
        features.check()?;
        Ok(features)
    }
}

/// Declarative registration record for one rule.
#[derive(Clone, Debug)]
pub struct RuleSpec {
    pub id: RuleId,
    pub name: &'static str,
    pub phase: Phase,
    pub feature: Option<Feature>,
    pub starters: &'static [u8],
    pub before: Vec<RuleId>,
    pub after: Vec<RuleId>,
    pub requires: Vec<RuleId>,
    pub can_interrupt_paragraph: bool,
    pub schema_version: u16,
    pub custom_inline: Option<CustomInlineFn>,
}

/// Immutable compiled dialect profile shared across revisions, directly owning
/// the live [`PhaseTable`] executed by `Kernel`.
#[derive(Clone, Debug)]
pub struct DialectProfile {
    features: FeatureSet,
    table: Arc<PhaseTable>,
    ordered_per_phase: BTreeMap<Phase, Vec<RuleSpec>>,
}

impl Default for DialectProfile {
    fn default() -> Self {
        Self::core()
    }
}

impl DialectProfile {
    /// Build and validate the canonical Markdown Core dialect profile.
    pub fn core() -> Self {
        ProfileBuilder::core()
            .build()
            .expect("canonical core profile must validate")
    }

    /// Build and validate the strict `CommonMark` baseline profile.
    pub fn commonmark() -> Self {
        ProfileBuilder::with_features(FeatureSet::commonmark())
            .build()
            .expect("commonmark profile must validate")
    }

    /// Build and validate the profile of `choice`.
    ///
    /// # Errors
    ///
    /// [`ProfileError`] when the choice enables and disables one feature
    /// or leaves a feature without one it requires.
    pub fn from_choice(choice: &ProfileChoice) -> Result<Self, ProfileError> {
        ProfileBuilder::with_features(choice.features()?).build()
    }

    /// Deterministic structural fingerprint of this profile's live [`PhaseTable`].
    pub fn id(&self) -> ProfileId {
        self.table.id()
    }

    /// Active feature set.
    pub fn features(&self) -> &FeatureSet {
        &self.features
    }

    /// Whether `feature` is enabled in this profile.
    pub fn has(&self, feature: Feature) -> bool {
        self.table.has_feature(feature)
    }

    /// Whether `id` is active in this profile.
    pub fn has_rule(&self, id: RuleId) -> bool {
        self.table.has_rule(id)
    }

    /// Deterministically ordered active rules in `phase`, directly mirroring
    /// the live [`PhaseTable`] execution sequence.
    pub fn rules_in(&self, phase: Phase) -> &[RuleSpec] {
        self.ordered_per_phase
            .get(&phase)
            .map_or(&[], Vec::as_slice)
    }

    /// Live compiled [`PhaseTable`] executed by [`crate::kernel::run::Kernel`].
    pub(crate) fn phase_table(&self) -> &Arc<PhaseTable> {
        &self.table
    }

    /// Shared reference wrapper.
    pub fn into_shared(self) -> Arc<Self> {
        Arc::new(self)
    }
}

/// Builder that validates dependencies, starter conflicts, and rule order
/// by compiling a live [`PhaseTable`].
#[derive(Clone, Debug)]
pub struct ProfileBuilder {
    features: FeatureSet,
    extra_elements: Vec<ElementSpec>,
    extra_rules: Vec<RuleSpec>,
    disabled_rules: Vec<RuleId>,
}

impl ProfileBuilder {
    /// Builder preloaded with all canonical Markdown Core rules and features.
    pub fn core() -> Self {
        Self::with_features(FeatureSet::core())
    }

    /// Builder preloaded with canonical rules filtered by `features`.
    pub fn with_features(features: FeatureSet) -> Self {
        Self {
            features,
            extra_elements: Vec::new(),
            extra_rules: Vec::new(),
            disabled_rules: Vec::new(),
        }
    }

    /// Enable or disable an extension feature atomically across all phases.
    #[must_use]
    pub fn set_feature(mut self, feature: Feature, enabled: bool) -> Self {
        if enabled {
            self.features.insert(feature);
        } else {
            self.features.remove(feature);
        }
        self
    }

    /// Explicitly enable or disable a specific rule by [`RuleId`].
    #[must_use]
    pub fn set_rule_enabled(mut self, id: RuleId, enabled: bool) -> Self {
        if enabled {
            self.disabled_rules.retain(|item| *item != id);
        } else if !self.disabled_rules.contains(&id) {
            self.disabled_rules.push(id);
        }
        self
    }

    /// Register an additional declarative [`RuleSpec`] into the profile.
    #[must_use]
    pub fn register_rule(mut self, spec: RuleSpec) -> Self {
        self.extra_rules.push(spec);
        self
    }

    /// Register an isolated `L3` [`ElementSpec`] directly into the profile.
    #[doc(hidden)]
    #[must_use]
    pub fn register_element(mut self, spec: ElementSpec) -> Self {
        self.extra_elements.push(spec);
        self
    }

    /// Validate rule uniqueness, required rules, acyclic order, and shared-byte
    /// conflict adjudication by compiling the live [`PhaseTable`].
    ///
    /// # Errors
    ///
    /// Returns [`ProfileError`] if a feature lacks one it requires, or a
    /// duplicate ID, absent required rule, loop, or unordered starter
    /// collision exists among active rules.
    pub fn build(self) -> Result<DialectProfile, ProfileError> {
        self.features.check()?;
        let mut specs: Vec<ElementSpec> = Vec::with_capacity(
            ALL_ELEMENTS.len() + self.extra_elements.len() + self.extra_rules.len(),
        );
        specs.extend_from_slice(ALL_ELEMENTS);
        specs.extend(self.extra_elements);

        let mut overrides: Vec<RuleOrderOverride> = Vec::with_capacity(self.extra_rules.len());
        let mut custom_meta: BTreeMap<RuleId, RuleSpec> = BTreeMap::new();
        for rule in self.extra_rules {
            specs.push(element_from_rule(&rule));
            overrides.push(RuleOrderOverride {
                id: rule.id,
                extra_before: rule.before.clone(),
                extra_after: rule.after.clone(),
                extra_requires: rule.requires.clone(),
                schema_version: rule.schema_version,
            });
            custom_meta.insert(rule.id, rule);
        }

        let table = PhaseTable::compile_with_overrides(
            &specs,
            self.features.to_mask(),
            &self.disabled_rules,
            &overrides,
        )?;

        let mut ordered_per_phase = BTreeMap::new();
        for phase in Phase::ALL {
            let live = table.rules_in(phase);
            let mut list = Vec::with_capacity(live.len());
            for elem in live {
                if let Some(found) = custom_meta.get(&elem.id) {
                    list.push(found.clone());
                } else {
                    list.push(rule_from_element(elem));
                }
            }
            ordered_per_phase.insert(phase, list);
        }

        Ok(DialectProfile {
            features: self.features,
            table: Arc::new(table),
            ordered_per_phase,
        })
    }
}

fn custom_inline_scan(probe: &mut InlineProbe<'_, '_>) -> InlineOutcome {
    let start = probe.cursor.pos();
    let Some(func) = probe.custom_fn else {
        return InlineOutcome::Miss(Miss::Refused { at: start });
    };
    let mut cur = probe.cursor;
    let mut buf = Vec::new();
    while let Some(byte) = cur.peek() {
        if matches!(byte, b'\n' | b'\r') || probe.host_delim == Some(byte) {
            break;
        }
        buf.push(byte);
        cur.step(1);
    }
    match func(&buf, 0) {
        Ok(matched) => {
            if matched.consumed == 0 || matched.consumed > buf.len() {
                return InlineOutcome::Miss(Miss::Refused { at: start });
            }
            let end = start + matched.consumed;
            let read_to = (start + matched.read_end).max(end).min(start + buf.len());
            let slot = probe.sink.push_text(matched.literal);
            probe
                .sink
                .push_leaf(Bounds::new(start, end), RecTag::CONTENT, 0, probe.rule.0);
            InlineOutcome::Atom {
                next_pos: end,
                read_to,
                state: ElemState {
                    rule: probe.rule,
                    flag: u16::from(matched.as_code),
                    word_a: 0,
                    word_b: 0,
                    aux: slot,
                },
            }
        }
        Err(horizon) => {
            if horizon >= buf.len() {
                InlineOutcome::Miss(Miss::Exhausted {
                    read_to: start + buf.len(),
                })
            } else {
                InlineOutcome::Miss(Miss::Refused {
                    at: start + horizon,
                })
            }
        }
    }
}

fn custom_inline_lower(view: &LowerView<'_>, state: ElemState, _children: Vec<Node>) -> Kind {
    let literal = view.aux_text(state.aux).unwrap_or("").to_string();
    if state.flag != 0 {
        Kind::Code { literal }
    } else {
        Kind::Text { literal }
    }
}

fn element_from_rule(rule: &RuleSpec) -> ElementSpec {
    let inline = if matches!(
        rule.phase,
        Phase::InlineLexical | Phase::Bracket | Phase::Delimiter | Phase::PostText
    ) {
        Some(InlineHooks {
            custom_fn: rule.custom_inline,
            ..InlineHooks::simple(custom_inline_scan, None)
        })
    } else {
        None
    };
    ElementSpec {
        id: rule.id,
        name: rule.name,
        phase: rule.phase,
        feature: rule.feature,
        starts: ByteMask::of(rule.starters),
        before: &[],
        after: &[],
        requires: &[],
        block: None,
        inline,
        semantic: SemanticHooks::inline(custom_inline_lower),
    }
}

fn rule_from_element(elem: &ElementSpec) -> RuleSpec {
    let can_interrupt_paragraph = matches!(elem.phase, Phase::Container | Phase::FlowLeaf)
        && elem.block.is_some_and(|bh| bh.can_interrupt_prose);
    RuleSpec {
        id: elem.id,
        name: elem.name,
        phase: elem.phase,
        feature: elem.feature,
        starters: static_starters(elem.starts),
        before: elem.before.to_vec(),
        after: elem.after.to_vec(),
        requires: elem.requires.to_vec(),
        can_interrupt_paragraph,
        schema_version: 1,
        custom_inline: elem.inline.and_then(|ih| ih.custom_fn),
    }
}

fn static_starters(mask: ByteMask) -> &'static [u8] {
    if mask == ByteMask::NONE {
        return &[];
    }
    let mut first = None;
    let mut last = 0usize;
    for (code, &byte) in ALL_BYTES.iter().enumerate() {
        if mask.has(byte) {
            if first.is_none() {
                first = Some(code);
            }
            last = code;
        }
    }
    first.map_or(&[], |lo| &ALL_BYTES[lo..=last])
}
