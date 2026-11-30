//! Profiles: which grammar features a parse uses.
//!
//! The dialect is every feature on. A feature is a set of construct entries
//! in the choice lists (`crate::choice`); a profile with a feature off
//! skips those entries, so the bytes they would start fall to the base
//! grammar (the next entries, or data).

/// A grammar feature a profile turns on or off.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Feature {
    /// Cross links and cross embeds (`[[a]]`, `![[a]]`).
    CrossLinks,
}

impl Feature {
    /// Every feature.
    pub const ALL: [Feature; 1] = [Feature::CrossLinks];

    fn bit(self) -> u32 {
        match self {
            Feature::CrossLinks => 1,
        }
    }

    /// The stable name of the feature.
    pub fn name(self) -> &'static str {
        match self {
            Feature::CrossLinks => "cross-links",
        }
    }
}

/// The grammar a parse uses: the features that are off.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Profile {
    off: u32,
}

impl Profile {
    /// The repository dialect, every feature on.
    pub fn dialect() -> Profile {
        Profile { off: 0 }
    }

    /// This profile with `feature` off.
    #[must_use]
    pub fn without(self, feature: Feature) -> Profile {
        Profile {
            off: self.off | feature.bit(),
        }
    }

    /// This profile with `feature` on.
    #[must_use]
    pub fn with(self, feature: Feature) -> Profile {
        Profile {
            off: self.off & !feature.bit(),
        }
    }

    /// Whether `feature` is on.
    pub fn has(self, feature: Feature) -> bool {
        self.off & feature.bit() == 0
    }
}
