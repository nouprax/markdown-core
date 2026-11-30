//! Editing sessions: a document that takes edits and answers each with a new
//! immutable snapshot, equal to a fresh parse of the new text, and a change
//! set (`docs/architecture/incremental-parsing.md`).
//!
//! Stage 0: the contract only. Every entry point reports that it is not
//! implemented yet, so the target fixtures (`specs/incremental`) run red.

pub mod text;
pub mod tree;

use crate::ast::Node;
use core::fmt;
use core::ops::Range;

/// A grammar feature a profile turns on or off.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Feature {
    CrossLinks,
}

/// The grammar a session parses with.
#[derive(Clone, Debug, Default)]
pub struct Profile {}

impl Profile {
    /// The repository dialect, every feature on.
    pub fn dialect() -> Profile {
        Profile {}
    }

    /// This profile with `feature` off.
    #[must_use]
    pub fn without(self, _feature: Feature) -> Profile {
        unimplemented!("stage 0")
    }
}

/// One version of a session's text.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Revision(pub u64);

/// A replacement of the bytes `range` of the base revision with `text`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Edit {
    pub range: Range<usize>,
    pub text: String,
}

impl Edit {
    pub fn new(range: Range<usize>, text: impl Into<String>) -> Edit {
        Edit {
            range,
            text: text.into(),
        }
    }
}

/// Why a batch of edits was refused. Nothing changes when a batch fails.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EditError {
    StaleRevision { base: Revision, current: Revision },
    OutOfBounds { edit: usize, range: Range<usize>, len: usize },
    NotCharBoundary { edit: usize, offset: usize },
    Overlap { first: usize, second: usize },
    Unimplemented,
}

impl EditError {
    pub fn code(&self) -> &'static str {
        match self {
            EditError::StaleRevision { .. } => "StaleRevision",
            EditError::OutOfBounds { .. } => "OutOfBounds",
            EditError::NotCharBoundary { .. } => "NotCharBoundary",
            EditError::Overlap { .. } => "Overlap",
            EditError::Unimplemented => "Unimplemented",
        }
    }
}

impl fmt::Display for EditError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{self:?}")
    }
}

impl std::error::Error for EditError {}

/// An open document.
#[derive(Debug)]
pub struct Session {}

/// One immutable revision of a session.
#[derive(Clone, Debug)]
pub struct Snapshot {}

/// A top-level block of a snapshot.
#[derive(Clone, Debug)]
pub struct Block {}

impl Block {
    pub fn kind(&self) -> &'static str {
        unimplemented!("stage 0")
    }
    pub fn span(&self) -> Range<usize> {
        unimplemented!("stage 0")
    }
    /// Whether `other` holds this very subtree, shared, not a copy.
    pub fn shares(&self, _other: &Block) -> bool {
        unimplemented!("stage 0")
    }
}

/// Where a reference label leads.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Resolution {
    pub dest: String,
    pub span: Range<usize>,
}

/// A text edit, in old and new coordinates.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TextChange {
    pub old: Range<usize>,
    pub new: Range<usize>,
}

/// Syntax replaced: the old range's blocks are gone, the new range's are new.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SyntaxChange {
    pub old: Range<usize>,
    pub new: Range<usize>,
}

/// A retained owner whose meaning changed because of a definition elsewhere.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SemanticChange {
    pub old: Range<usize>,
    pub new: Range<usize>,
    pub keys: Vec<String>,
}

/// What an accepted batch changed.
#[derive(Clone, Debug, Default)]
pub struct ChangeSet {
    pub text: Vec<TextChange>,
    pub syntax: Vec<SyntaxChange>,
    pub semantic: Vec<SemanticChange>,
}

impl ChangeSet {
    pub fn is_empty(&self) -> bool {
        self.text.is_empty() && self.syntax.is_empty() && self.semantic.is_empty()
    }
}

/// Work counters of one transaction.
#[derive(Clone, Debug, Default)]
pub struct Work {
    pub full_parses: usize,
    pub fallbacks: Vec<String>,
    pub block_lines: usize,
    pub inline_regions: usize,
    /// The inline regions parsed, in new coordinates.
    pub reinlined: Vec<Range<usize>>,
}

impl Work {
    pub fn is_zero(&self) -> bool {
        self.full_parses == 0
            && self.fallbacks.is_empty()
            && self.block_lines == 0
            && self.inline_regions == 0
    }
}

/// The result of an accepted batch.
#[derive(Debug)]
pub struct Applied {
    pub snapshot: Snapshot,
    pub changes: ChangeSet,
    pub work: Work,
}

impl Session {
    pub fn open(_text: &str, _profile: &Profile) -> Session {
        unimplemented!("stage 0: the session engine is not implemented")
    }

    pub fn snapshot(&self) -> Snapshot {
        unimplemented!("stage 0: the session engine is not implemented")
    }

    pub fn apply_edits(&mut self, _base: Revision, _edits: &[Edit]) -> Result<Applied, EditError> {
        Err(EditError::Unimplemented)
    }

    pub fn reconfigure(&mut self, _profile: &Profile) -> Applied {
        unimplemented!("stage 0")
    }
}

impl Snapshot {
    pub fn revision(&self) -> Revision {
        unimplemented!("stage 0")
    }
    pub fn text(&self) -> String {
        unimplemented!("stage 0")
    }
    pub fn document(&self) -> Node {
        unimplemented!("stage 0")
    }
    pub fn blocks(&self) -> Vec<Block> {
        unimplemented!("stage 0")
    }
    /// The kind and span of the deepest node over `offset`.
    pub fn node_at(&self, _offset: usize) -> Option<(&'static str, Range<usize>)> {
        unimplemented!("stage 0")
    }
    /// The physical fragments of the inline host over `offset`.
    pub fn host_fragments(&self, _offset: usize) -> Vec<Range<usize>> {
        unimplemented!("stage 0")
    }
    pub fn resolve(&self, _label: &str) -> Option<Resolution> {
        unimplemented!("stage 0")
    }
    /// Whether `structure` of this snapshot equals that of `other`:
    /// segmentation, events and nodes, positions relative.
    pub fn same_structure(&self, _other: &Snapshot) -> Result<(), String> {
        unimplemented!("stage 0")
    }
}

pub mod segment;

/// The segmented parse of `source`, every segment parsed in the whole text.
#[doc(hidden)]
pub fn parse_segmented(source: &str) -> (Node, Vec<(usize, usize)>) {
    use crate::ast::{Bounds, Kind};
    use crate::parser::LabelSet;
    let bytes = source.as_bytes();
    let mut parts = vec![];
    let mut start = 0;
    loop {
        let prefix = usize::from(start > 0);
        let window = &bytes[start - prefix..];
        let part = segment::parse_block(window, prefix);
        let len = part.len;
        parts.push((start, part));
        start += len;
        if start >= bytes.len() {
            break;
        }
    }
    let mut set = LabelSet::default();
    for (_, part) in &parts {
        set.links.extend(part.links.iter().cloned());
        set.notes.extend(part.notes.iter().cloned());
    }
    let mut content = vec![];
    let mut metadata = None;
    let mut spans = vec![];
    for (start, part) in &parts {
        let window = &bytes[start - part.prefix..];
        let (events, _) = segment::parse_inline(&part.events, window, &set);
        let (nodes, meta) = segment::compile(&events, window, part.prefix);
        for mut node in nodes {
            crate::to_ast::shift(&mut node, *start, true);
            content.push(node);
        }
        if let Some(mut meta) = meta {
            crate::to_ast::shift(&mut meta, *start, true);
            metadata = Some(Box::new(meta));
        }
        spans.push((*start, start + part.len));
    }
    (
        Node::new(
            Kind::Document { metadata, content },
            Bounds::new(0, crate::to_ast::line_start_before_end(bytes)),
        ),
        spans,
    )
}
