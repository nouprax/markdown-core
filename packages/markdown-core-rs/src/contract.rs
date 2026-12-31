//! Shared `L0` leaf vocabulary types (`RuleId`, `Phase`, `Feature`, `MarkRole`,
//! `MarkState`, `DefKey`, `DefRecord`, `Miss`, and the 16-byte `TapeRec` /
//! `ElemState` syntax IR).
//!
//! Pure data definitions at the bottom of the tier hierarchy alongside [`crate::ast`]:
//! this module reaches no higher tier.

use crate::ast::Attributes;
use crate::ast::Bounds;
pub use crate::features::{Base, Feature};

/// Sentinel `u32` slot or mate index indicating absence (`u32::MAX`).
pub const NONE_LINK: u32 = u32::MAX;

/// Stable fingerprint of a compiled dialect profile.
#[derive(Clone, Copy, Debug, Default, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct ProfileId(pub u64);

/// Monotonic document revision identifier within a session.
#[derive(Clone, Copy, Debug, Default, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct Revision(pub u64);

/// Session-stable block owner identifier.
#[derive(Clone, Copy, Debug, Default, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct OwnerId(pub u64);

/// Session-stable inline host identifier.
#[derive(Clone, Copy, Debug, Default, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct HostId(pub u64);

/// Stable identifier of a block, inline, or resolution rule.
#[derive(Clone, Copy, Debug, Default, Eq, Hash, Ord, PartialEq, PartialOrd)]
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

    pub const TASK_CHECK: Self = Self(100);
    pub const LIST_WRAP: Self = Self(101);
    pub const DEF_LIST_WRAP: Self = Self(102);
    pub const TABLE_ROW: Self = Self(103);
    pub const TABLE_CELL: Self = Self(104);
    pub const SOFT_BREAK: Self = Self(105);
    pub const HARD_BREAK_SPACE: Self = Self(106);
    pub const SPAN_PAIR: Self = Self(107);
    pub const EMAIL_AUTOLINK: Self = Self(108);
    pub const SPECIMEN_DEF: Self = Self(109);
    pub const DIRECTIVE_LABEL: Self = Self(110);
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

impl Phase {
    pub const ALL: [Self; 8] = [
        Self::Envelope,
        Self::Container,
        Self::FlowLeaf,
        Self::ContentDef,
        Self::InlineLexical,
        Self::Bracket,
        Self::Delimiter,
        Self::PostText,
    ];
}

/// Validation error when compiling a dialect profile.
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

/// Error returned by session or text operations without mutating state.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum SessionError {
    /// Provided `base_revision` does not equal the session's current revision.
    StaleRevision {
        expected: Revision,
        actual: Revision,
    },
    /// Edit `range` exceeds document bounds or has `start > end`.
    OutOfBounds { range: Bounds, len: usize },
    /// Edit `range` starts or ends inside a multi-byte UTF-8 scalar.
    NotCharBorder { offset: usize },
    /// Two edits in the same batch overlap or insert twice at the same offset.
    EditOverlap { first: Bounds, second: Bounds },
    /// Point insertion lands inside or on the border of a non-empty replacement in the same batch.
    BorderInsert {
        insert_at: usize,
        replacement: Bounds,
    },
    /// Dialect profile failed validation.
    InvalidProfile(ProfileError),
    /// Reserved contract variant.
    Unimplemented,
}

/// The side of a delimiter in its construct.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
#[repr(u8)]
pub enum MarkRole {
    Open = 0,
    Close = 1,
    /// Between the two, as `](` of a link.
    Inner = 2,
}

impl MarkRole {
    pub const fn from_code(code: u8) -> Option<Self> {
        match code {
            0 => Some(Self::Open),
            1 => Some(Self::Close),
            2 => Some(Self::Inner),
            _ => None,
        }
    }
}

/// Whether a delimiter formed its construct.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
#[repr(u8)]
pub enum MarkState {
    /// It formed its construct.
    Paired = 0,
    /// It could open, and its host (for a block: the document) ended before
    /// a byte refused it.
    Unclosed = 1,
    /// It could close or open, and nothing was left for it to pair with.
    Unmatched = 2,
    /// Its brackets are balanced, and no resource or definition is there.
    Unresolved = 3,
}

impl MarkState {
    pub const fn from_code(code: u8) -> Option<Self> {
        match code {
            0 => Some(Self::Paired),
            1 => Some(Self::Unclosed),
            2 => Some(Self::Unmatched),
            3 => Some(Self::Unresolved),
            _ => None,
        }
    }
}

/// Exact 16-byte opaque state carried for an open container or block/inline construct.
///
/// Interpreted exclusively by the owning `ElementSpec` callbacks (`rule`).
#[repr(C)]
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct ElemState {
    pub rule: RuleId,
    pub flag: u16,
    pub word_a: u32,
    pub word_b: u32,
    pub aux: u32,
}

impl Default for ElemState {
    #[inline]
    fn default() -> Self {
        Self {
            rule: RuleId::default(),
            flag: 0,
            word_a: 0,
            word_b: 0,
            aux: NONE_LINK,
        }
    }
}

const _: () = assert!(core::mem::size_of::<ElemState>() == 16);

/// Flag bit on `RecTag::EXIT`: `Exit` carries a cross-piece `FoldPrior` state in `TapeAux::states[link]`.
pub const EXIT_FOLDED: u8 = 1;

/// Packed `u8` tag inside [`TapeRec`].
#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
#[repr(transparent)]
pub struct RecTag(pub u8);

impl RecTag {
    pub const ENTER: Self = Self(0);
    pub const EXIT: Self = Self(1);
    pub const CONTENT: Self = Self(2);
    pub const PREFIX: Self = Self(3);
    pub const SPACE: Self = Self(4);
    pub const LITERAL: Self = Self(5);
    pub const HOST: Self = Self(15);
    const DELIM_BASE: u8 = 16;

    pub const fn delimiter(role: MarkRole, state: MarkState) -> Self {
        Self(Self::DELIM_BASE + (role as u8) * 4 + (state as u8))
    }

    pub const fn as_delimiter(self) -> Option<(MarkRole, MarkState)> {
        if self.0 < Self::DELIM_BASE || self.0 >= Self::DELIM_BASE + 12 {
            return None;
        }
        let code = self.0 - Self::DELIM_BASE;
        let Some(role) = MarkRole::from_code(code / 4) else {
            return None;
        };
        let Some(state) = MarkState::from_code(code % 4) else {
            return None;
        };
        Some((role, state))
    }

    pub const fn is_leaf(self) -> bool {
        self.0 >= Self::CONTENT.0 && self.0 != Self::HOST.0
    }
}

/// Exact 16-byte relative syntax record: the sole syntax IR stored on a piece.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct TapeRec {
    pub rel_start: u32,
    pub rel_end: u32,
    pub link: u32,
    pub tag: RecTag,
    pub flag: u8,
    pub rule_or_depth: u16,
}

const _: () = assert!(core::mem::size_of::<TapeRec>() == 16);

/// Per-piece immutable side table referenced by [`TapeRec::link`] and [`ElemState::aux`].
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct TapeAux {
    pub states: Box<[ElemState]>,
    pub mates: Box<[u32]>,
    pub texts: Box<[Box<str>]>,
    pub attrs: Box<[Attributes]>,
}

/// Uniform failure classification for `MarkState` (`Unclosed` vs `Literal`) and `BarrenCache`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Miss {
    /// Input reached piece/host/document border while construct remained completable.
    Exhausted { read_to: usize },
    /// Byte at `at` made completion syntactically impossible regardless of suffix bytes.
    Refused { at: usize },
}

/// Normalized semantic definition key shared across `L0..L5`.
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
    pub bounds: Bounds,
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
