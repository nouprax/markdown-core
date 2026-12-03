//! Dialect profile compilation, feature switches, order validation,
//! and custom rule registration.

use crate::ast::Bounds;
pub use crate::session::features::{Base, Feature};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

/// Stable fingerprint of a compiled [`DialectProfile`].
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct ProfileId(pub u64);

/// Stable identifier of a block, inline, or resolution rule.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct RuleId(pub u16);

impl RuleId {
    pub const FRONTMATTER: Self = Self(1);
    pub const BLOCK_QUOTE: Self = Self(2);
    pub const LIST_ITEM: Self = Self(3);
    pub const FOOTNOTE_DEF: Self = Self(4);
    pub const DIRECTIVE_CONTAINER: Self = Self(5);
    pub const DEFINITION_BODY: Self = Self(6);
    pub const BLANK_LINE: Self = Self(7);
    pub const CODE_INDENTED: Self = Self(8);
    pub const CALLOUT_HEADER: Self = Self(9);
    pub const FORMULA_FLOW: Self = Self(10);
    pub const RAW_FLOW: Self = Self(11);
    pub const HTML_FLOW: Self = Self(12);
    pub const HEADING_ATX: Self = Self(13);
    pub const HEADING_SETEXT: Self = Self(14);
    pub const THEMATIC_BREAK: Self = Self(15);
    pub const DIRECTIVE_LEAF: Self = Self(16);
    pub const COMMENT_FLOW: Self = Self(17);
    pub const BLOCK_IDENTIFIER: Self = Self(18);
    pub const DEFINITION_TERM: Self = Self(19);
    pub const TABLE: Self = Self(20);
    pub const REFERENCE_DEF: Self = Self(21);
    pub const PARAGRAPH: Self = Self(22);

    pub const FORMULA_ESCAPE: Self = Self(40);
    pub const CHAR_ESCAPE: Self = Self(41);
    pub const CHAR_REFERENCE: Self = Self(42);
    pub const HARD_BREAK_ESCAPE: Self = Self(43);
    pub const CODE_INLINE: Self = Self(44);
    pub const AUTOLINK: Self = Self(45);
    pub const HTML_INLINE: Self = Self(46);
    pub const AUTOLINK_LITERAL: Self = Self(47);
    pub const FORMULA_INLINE: Self = Self(48);
    pub const COMMENT_INLINE: Self = Self(49);
    pub const CROSS_LINK: Self = Self(50);
    pub const INLINE_NOTE_START: Self = Self(51);
    pub const FOOTNOTE_CALL_START: Self = Self(52);
    pub const LINK_START: Self = Self(53);
    pub const IMAGE_START: Self = Self(54);
    pub const LABEL_END: Self = Self(55);
    pub const CITATION_INLINE: Self = Self(56);
    pub const DIRECTIVE_INLINE: Self = Self(57);
    pub const TOPIC_INLINE: Self = Self(58);
    pub const ATTENTION: Self = Self(59);
    pub const ATTRIBUTES_INLINE: Self = Self(60);
    pub const TEXT_POST: Self = Self(61);
}

/// Execution phase in which a rule participates.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub enum Phase {
    Envelope,
    Container,
    FlowLeaf,
    ContentDef,
    InlineLexical,
    Bracket,
    Delimiter,
    PostText,
}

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

impl FeatureSet {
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

/// Action returned by a custom inline rule when probing a slice.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CustomInlineMatch {
    /// Consumed UTF-8 bytes from the probe cursor.
    pub consumed: usize,
    /// Conservative read horizon relative to the inline buffer start.
    pub read_end: usize,
    /// Emitted inline literal.
    pub literal: String,
    /// Whether to emit as [`crate::ast::Kind::Code`] (`true`) or [`crate::ast::Kind::Text`] (`false`).
    pub as_code: bool,
}

/// Pure function pointer for custom inline rules registered in tests or extensions.
pub type CustomInlineFn = fn(input: &[u8], cursor: usize) -> Result<CustomInlineMatch, usize>;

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

/// Validation error when compiling a [`DialectProfile`].
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ProfileError {
    DuplicateRule(RuleId),
    AbsentRequired {
        rule: RuleId,
        absent: RuleId,
    },
    OrderLoop(Phase),
    UnorderedConflict {
        phase: Phase,
        first: RuleId,
        second: RuleId,
        byte: u8,
    },
    /// `feature` is enabled and `absent`, which it requires, is not.
    AbsentFeature {
        feature: Feature,
        absent: Feature,
    },
    /// The feature is both enabled and disabled.
    ContradictedFeature(Feature),
    /// No feature has this code.
    UnknownFeature(u16),
    /// No base has this code.
    UnknownBase(u8),
}

/// Immutable compiled dialect profile shared across revisions.
#[derive(Clone, Debug)]
pub struct DialectProfile {
    id: ProfileId,
    features: FeatureSet,
    active_rules: BTreeSet<RuleId>,
    ordered_per_phase: BTreeMap<Phase, Vec<RuleSpec>>,
    custom_inline: Vec<(usize, RuleSpec)>,
    custom_marks: [bool; 256],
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

    /// Deterministic structural fingerprint of this profile.
    pub fn id(&self) -> ProfileId {
        self.id
    }

    /// Active feature set.
    pub fn features(&self) -> &FeatureSet {
        self.features_ref()
    }

    fn features_ref(&self) -> &FeatureSet {
        &self.features
    }

    /// Whether `feature` is enabled in this profile.
    pub fn has(&self, feature: Feature) -> bool {
        self.features.contains(feature)
    }

    /// Whether `id` is active in this profile.
    pub fn has_rule(&self, id: RuleId) -> bool {
        self.active_rules.contains(&id)
    }

    /// Deterministically ordered active rules in `phase`.
    pub fn rules_in(&self, phase: Phase) -> &[RuleSpec] {
        self.ordered_per_phase
            .get(&phase)
            .map_or(&[], Vec::as_slice)
    }

    /// Whether any active custom inline rule starts at `byte`.
    pub(crate) fn marks_custom_inline(&self, byte: u8) -> bool {
        self.custom_marks[byte as usize]
    }

    /// Active custom inline rules paired with their `text::CHOICE` insertion slot.
    pub(crate) fn custom_inline_slots(&self) -> &[(usize, RuleSpec)] {
        &self.custom_inline
    }

    /// Shared reference wrapper.
    pub fn into_shared(self) -> Arc<Self> {
        Arc::new(self)
    }
}

/// Builder that validates dependencies, starter conflicts, and rule order.
#[derive(Clone, Debug)]
pub struct ProfileBuilder {
    features: FeatureSet,
    rules: Vec<RuleSpec>,
    disabled_rules: BTreeSet<RuleId>,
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
            rules: builtin_rules(),
            disabled_rules: BTreeSet::new(),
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
            self.disabled_rules.remove(&id);
        } else {
            self.disabled_rules.insert(id);
        }
        self
    }

    /// Register an additional rule into the profile.
    #[must_use]
    pub fn register_rule(mut self, spec: RuleSpec) -> Self {
        self.rules.push(spec);
        self
    }

    /// Validate rule uniqueness, required rules, acyclic order, and shared-byte conflict adjudication.
    ///
    /// # Errors
    ///
    /// Returns [`ProfileError`] if a feature lacks one it requires, or a
    /// duplicate ID, absent required rule, loop, or unordered starter
    /// collision exists among active rules.
    pub fn build(self) -> Result<DialectProfile, ProfileError> {
        self.features.check()?;
        let mut seen = BTreeSet::new();
        for rule in &self.rules {
            if !seen.insert(rule.id) {
                return Err(ProfileError::DuplicateRule(rule.id));
            }
        }

        let active: Vec<RuleSpec> = self
            .rules
            .into_iter()
            .filter(|r| {
                !self.disabled_rules.contains(&r.id)
                    && r.feature.is_none_or(|f| self.features.contains(f))
            })
            .collect();

        let active_ids: BTreeSet<RuleId> = active.iter().map(|r| r.id).collect();
        for rule in &active {
            for req in &rule.requires {
                if !active_ids.contains(req) {
                    return Err(ProfileError::AbsentRequired {
                        rule: rule.id,
                        absent: *req,
                    });
                }
            }
        }

        let mut bucketed: BTreeMap<Phase, Vec<RuleSpec>> = BTreeMap::new();
        for rule in active {
            bucketed.entry(rule.phase).or_default().push(rule);
        }

        let mut ordered_per_phase = BTreeMap::new();
        let mut custom_inline = Vec::new();
        let mut custom_marks = [false; 256];
        for (phase, phase_rules) in bucketed {
            let sorted = topo_sort_and_check_conflicts(phase, phase_rules)?;
            for (idx, spec) in sorted.iter().enumerate() {
                if spec.custom_inline.is_some() {
                    for &b in spec.starters {
                        custom_marks[b as usize] = true;
                    }
                    let mut slot = 0usize;
                    for prior in &sorted[..idx] {
                        if prior.custom_inline.is_none()
                            && shared_starter(prior.starters, spec.starters).is_some()
                        {
                            slot = slot.max(text_slot_after(prior.id));
                        }
                    }
                    custom_inline.push((slot, spec.clone()));
                }
            }
            ordered_per_phase.insert(phase, sorted);
        }

        let id = compute_profile_id(&self.features, &ordered_per_phase);
        Ok(DialectProfile {
            id,
            features: self.features,
            active_rules: active_ids,
            ordered_per_phase,
            custom_inline,
            custom_marks,
        })
    }
}

fn text_slot_after(id: RuleId) -> usize {
    match id {
        RuleId::CROSS_LINK => 1,
        RuleId::FORMULA_INLINE | RuleId::FORMULA_ESCAPE => 3,
        RuleId::CODE_INLINE => 4,
        RuleId::CHAR_REFERENCE => 5,
        RuleId::COMMENT_INLINE => 6,
        RuleId::DIRECTIVE_INLINE => 8,
        RuleId::CITATION_INLINE => 9,
        RuleId::TOPIC_INLINE => 10,
        RuleId::AUTOLINK => 13,
        RuleId::HTML_INLINE => 14,
        RuleId::AUTOLINK_LITERAL => 16,
        RuleId::CHAR_ESCAPE => 19,
        RuleId::HARD_BREAK_ESCAPE => 20,
        _ => 0,
    }
}

fn topo_sort_and_check_conflicts(
    phase: Phase,
    rules: Vec<RuleSpec>,
) -> Result<Vec<RuleSpec>, ProfileError> {
    let per_id: BTreeMap<RuleId, RuleSpec> = rules.into_iter().map(|r| (r.id, r)).collect();
    let all_ids: Vec<RuleId> = per_id.iter().map(|(&id, _)| id).collect();
    let mut out_set: BTreeMap<RuleId, BTreeSet<RuleId>> =
        all_ids.iter().map(|&id| (id, BTreeSet::new())).collect();
    let mut in_count: BTreeMap<RuleId, usize> = all_ids.iter().map(|&id| (id, 0)).collect();

    for (&id, spec) in &per_id {
        for &later in &spec.before {
            if per_id.contains_key(&later) {
                let inserted = out_set.entry(id).or_default().insert(later);
                if inserted {
                    *in_count.entry(later).or_default() += 1;
                }
            }
        }
        for &earlier in &spec.after {
            if per_id.contains_key(&earlier) {
                let inserted = out_set.entry(earlier).or_default().insert(id);
                if inserted {
                    *in_count.entry(id).or_default() += 1;
                }
            }
        }
    }

    let mut open_ids: BTreeSet<RuleId> = in_count
        .iter()
        .filter_map(|(&id, &d)| (d == 0).then_some(id))
        .collect();
    let mut order = Vec::with_capacity(per_id.len());
    while let Some(id) = open_ids.pop_first() {
        order.push(id);
        if let Some(nexts) = out_set.get(&id) {
            for &next in nexts {
                let slot = in_count.entry(next).or_default();
                *slot -= 1;
                if *slot == 0 {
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
            let a = all_ids[i];
            let b = all_ids[k];
            if let Some(shared_byte) = shared_starter(per_id[&a].starters, per_id[&b].starters) {
                let ordered = reachable[&a].contains(&b) || reachable[&b].contains(&a);
                if !ordered {
                    return Err(ProfileError::UnorderedConflict {
                        phase,
                        first: a,
                        second: b,
                        byte: shared_byte,
                    });
                }
            }
        }
    }

    Ok(order.into_iter().map(|id| per_id[&id].clone()).collect())
}

type FlowRow = (RuleId, &'static str, Option<Feature>, &'static [u8], bool);

fn shared_starter(a: &[u8], b: &[u8]) -> Option<u8> {
    a.iter().find(|&&byte| b.contains(&byte)).copied()
}

#[allow(clippy::cast_possible_truncation)]
fn compute_profile_id(
    features: &FeatureSet,
    ordered_per_phase: &BTreeMap<Phase, Vec<RuleSpec>>,
) -> ProfileId {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    let mix = |h: &mut u64, v: u64| {
        *h ^= v;
        *h = ((u128::from(*h) * 0x0100_0000_01b3) & u128::from(u64::MAX)) as u64;
    };
    for f in Feature::ALL {
        mix(&mut hash, u64::from(features.contains(f)));
    }
    for (&phase, specs) in ordered_per_phase {
        mix(&mut hash, phase as u64 + 17);
        mix(&mut hash, specs.len() as u64);
        for s in specs {
            mix(&mut hash, u64::from(s.id.0));
            mix(&mut hash, s.phase as u64 + 3);
            mix(&mut hash, s.feature.map_or(0, |f| f as u64 + 1));
            mix(&mut hash, s.starters.len() as u64);
            for &b in s.starters {
                mix(&mut hash, u64::from(b));
            }
            mix(&mut hash, s.before.len() as u64);
            for dep in &s.before {
                mix(&mut hash, u64::from(dep.0));
            }
            mix(&mut hash, s.after.len() as u64);
            for dep in &s.after {
                mix(&mut hash, u64::from(dep.0));
            }
            mix(&mut hash, s.requires.len() as u64);
            for req in &s.requires {
                mix(&mut hash, u64::from(req.0));
            }
            mix(&mut hash, u64::from(s.can_interrupt_paragraph));
            mix(&mut hash, u64::from(s.schema_version));
            mix(
                &mut hash,
                s.custom_inline.map_or(0, |fp| fp as usize as u64),
            );
        }
    }
    ProfileId(hash)
}

#[allow(clippy::vec_init_then_push)]
fn builtin_rules() -> Vec<RuleSpec> {
    let mut rules = Vec::new();
    let add = |rules: &mut Vec<RuleSpec>,
               id: RuleId,
               name: &'static str,
               phase: Phase,
               feature: Option<Feature>,
               starters: &'static [u8],
               before: &[RuleId],
               interrupt: bool| {
        rules.push(RuleSpec {
            id,
            name,
            phase,
            feature,
            starters,
            before: before.to_vec(),
            after: Vec::new(),
            requires: Vec::new(),
            can_interrupt_paragraph: interrupt,
            schema_version: 1,
            custom_inline: None,
        });
    };

    add(
        &mut rules,
        RuleId::FRONTMATTER,
        "frontmatter",
        Phase::Envelope,
        Some(Feature::Properties),
        b"-",
        &[],
        false,
    );

    // Each rule of a chain is before each one after it, so the order holds
    // whichever of them a profile leaves out.
    let container_chain: &[FlowRow] = &[
        (RuleId::BLOCK_QUOTE, "block_quote", None, b"\t >", true),
        (
            RuleId::LIST_ITEM,
            "list_item",
            None,
            b"\t *+-0123456789",
            true,
        ),
        (
            RuleId::FOOTNOTE_DEF,
            "footnote_definition",
            Some(Feature::Footnotes),
            b"\t [",
            true,
        ),
        (
            RuleId::DIRECTIVE_CONTAINER,
            "directive_container",
            Some(Feature::Directives),
            b"\t :",
            true,
        ),
        (
            RuleId::DEFINITION_BODY,
            "definition_body",
            Some(Feature::DefinitionLists),
            b"\t :",
            false,
        ),
    ];
    for idx in 0..container_chain.len() {
        let (id, name, feature, starters, interrupt) = container_chain[idx];
        let later: Vec<RuleId> = container_chain[(idx + 1)..]
            .iter()
            .map(|entry| entry.0)
            .collect();
        add(
            &mut rules,
            id,
            name,
            Phase::Container,
            feature,
            starters,
            &later,
            interrupt,
        );
    }

    let flow_chain: &[FlowRow] = &[
        (RuleId::BLANK_LINE, "blank_line", None, b"\t \n\r", true),
        (RuleId::CODE_INDENTED, "code_indented", None, b"\t ", false),
        (RuleId::CALLOUT_HEADER, "callout_header", Some(Feature::Callouts), b"\t [", false),
        (RuleId::FORMULA_FLOW, "formula_flow", Some(Feature::Formulas), b"\t $\\", true),
        (RuleId::RAW_FLOW, "raw_flow", None, b"\t `~", true),
        (RuleId::HTML_FLOW, "html_flow", None, b"\t <", true),
        (RuleId::HEADING_ATX, "heading_atx", None, b"\t #", true),
        (RuleId::HEADING_SETEXT, "heading_setext", None, b"\t -=", true),
        (RuleId::THEMATIC_BREAK, "thematic_break", None, b"\t *_-", true),
        (RuleId::DIRECTIVE_LEAF, "directive_leaf", Some(Feature::Directives), b"\t :", true),
        (RuleId::COMMENT_FLOW, "comment_flow", Some(Feature::Comments), b"\t %", true),
        (RuleId::BLOCK_IDENTIFIER, "block_identifier", Some(Feature::BlockIdentifiers), b"\t #", false),
        (RuleId::DEFINITION_TERM, "definition_term", Some(Feature::DefinitionLists), b"abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789\t *_[`", false),
        (RuleId::TABLE, "table", Some(Feature::Tables), b"\t |:-", true),
        (RuleId::PARAGRAPH, "paragraph", None, b"\t !\"#$%&'()*+,-./0123456789:;<=>?@ABCDEFGHIJKLMNOPQRSTUVWXYZ[\\]^_`abcdefghijklmnopqrstuvwxyz{|}~", false),
    ];
    for idx in 0..flow_chain.len() {
        let (id, name, feature, starters, interrupt) = flow_chain[idx];
        let later: Vec<RuleId> = flow_chain[(idx + 1)..]
            .iter()
            .map(|entry| entry.0)
            .collect();
        add(
            &mut rules,
            id,
            name,
            Phase::FlowLeaf,
            feature,
            starters,
            &later,
            interrupt,
        );
    }

    add(
        &mut rules,
        RuleId::REFERENCE_DEF,
        "reference_definition",
        Phase::ContentDef,
        None,
        b"\t [",
        &[],
        false,
    );

    let inline_chain: &[(RuleId, &'static str, Option<Feature>, &'static [u8])] = &[
        (
            RuleId::FORMULA_ESCAPE,
            "formula_escape",
            Some(Feature::Formulas),
            b"\\",
        ),
        (RuleId::HARD_BREAK_ESCAPE, "hard_break_escape", None, b"\\"),
        (RuleId::CHAR_ESCAPE, "character_escape", None, b"\\"),
        (RuleId::CHAR_REFERENCE, "character_reference", None, b"&"),
        (RuleId::CODE_INLINE, "code_inline", None, b"`"),
        (RuleId::AUTOLINK, "autolink", None, b"<"),
        (RuleId::HTML_INLINE, "html_inline", None, b"<"),
        (
            RuleId::AUTOLINK_LITERAL,
            "autolink_literal",
            Some(Feature::AutolinkLiteral),
            b"hHfFwW",
        ),
        (
            RuleId::FORMULA_INLINE,
            "formula_inline",
            Some(Feature::Formulas),
            b"$",
        ),
        (
            RuleId::COMMENT_INLINE,
            "comment_inline",
            Some(Feature::Comments),
            b"%",
        ),
        (
            RuleId::CROSS_LINK,
            "cross_link",
            Some(Feature::CrossLinks),
            b"![",
        ),
        (
            RuleId::CITATION_INLINE,
            "citation_inline",
            Some(Feature::Citations),
            b"-@",
        ),
        (
            RuleId::DIRECTIVE_INLINE,
            "directive_inline",
            Some(Feature::Directives),
            b":",
        ),
        (
            RuleId::TOPIC_INLINE,
            "topic_inline",
            Some(Feature::Topics),
            b"#",
        ),
        (
            RuleId::ATTRIBUTES_INLINE,
            "attributes_inline",
            Some(Feature::Attributes),
            b"{",
        ),
    ];
    for idx in 0..inline_chain.len() {
        let (id, name, feature, starters) = inline_chain[idx];
        let later: Vec<RuleId> = inline_chain[(idx + 1)..]
            .iter()
            .map(|entry| entry.0)
            .collect();
        add(
            &mut rules,
            id,
            name,
            Phase::InlineLexical,
            feature,
            starters,
            &later,
            false,
        );
    }

    let bracket_chain: &[(RuleId, &'static str, Option<Feature>, &'static [u8])] = &[
        (
            RuleId::INLINE_NOTE_START,
            "inline_note_start",
            Some(Feature::InlineNotes),
            b"^",
        ),
        (
            RuleId::FOOTNOTE_CALL_START,
            "footnote_call_start",
            Some(Feature::Footnotes),
            b"[",
        ),
        (RuleId::IMAGE_START, "image_start", None, b"!"),
        (RuleId::LINK_START, "link_start", None, b"["),
        (RuleId::LABEL_END, "label_end", None, b"]"),
    ];
    for idx in 0..bracket_chain.len() {
        let (id, name, feature, starters) = bracket_chain[idx];
        let later: Vec<RuleId> = bracket_chain[(idx + 1)..]
            .iter()
            .map(|entry| entry.0)
            .collect();
        add(
            &mut rules,
            id,
            name,
            Phase::Bracket,
            feature,
            starters,
            &later,
            false,
        );
    }

    add(
        &mut rules,
        RuleId::ATTENTION,
        "attention_delimiters",
        Phase::Delimiter,
        None,
        b"*_~^=+",
        &[],
        false,
    );
    add(
        &mut rules,
        RuleId::TEXT_POST,
        "text_post_resolve",
        Phase::PostText,
        None,
        b"@#:",
        &[],
        false,
    );

    let _ = Bounds::new(0, 0);
    rules
}
