//! A tokenizer glues states from the state machine together.
//!
//! It facilitates everything needed to turn bytes into events with a state
//! machine.
//! It also enables the logic needed for parsing markdown, such as an
//! [`attempt`][] to try and parse something, which can succeed or, when
//! unsuccessful, revert the attempt.
//!
//! [`attempt`]: Tokenizer::attempt

use crate::construct::attention::{Lot, Pair};
use crate::construct::citation::{CiteScan, Cursor};
use crate::construct::formula::Form;
use crate::event::{Event, Kind, Link, Name, Point, VOID_EVENTS};
use crate::parser::ParseState;
use crate::resolve::{call as call_resolve, Name as ResolveName};
use crate::session::index::DefKey;
use crate::session::profile::{Feature, RuleId};
use crate::session::tree::BareRole;
use crate::state::{call, Name as StateName, State};
use crate::subtokenize::Subresult;

use crate::util::line::Line;
use crate::util::{constant::TAB_SIZE, edit_map::EditMap};
use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;

/// Containers.
///
/// Containers are found when tokenizing
/// [document content][crate::construct::document].
/// They parse a portion at the start of one or more lines.
/// The rest of those lines is a different content type (specifically, flow),
/// which they “contain”.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Container {
    /// [Block quote][crate::construct::block_quote].
    BlockQuote,
    /// [List item][crate::construct::list_item].
    ListItem,
    /// [GFM: Footnote definition][crate::construct::footnote_definition].
    FootnoteDefinition,
    /// [Directive (container)][crate::construct::directive_container].
    Directive,
    /// [Definition body][crate::construct::definition_body].
    DefinitionBody,
}

/// Cross-tile lifecycle of a frame on [`Document::stack`].
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum Resume {
    /// Opened within the current tile.
    #[default]
    Local,
    /// Entered in an earlier tile and still open in this tile's token stream.
    Open,
    /// Entered and exited in an earlier tile, still on `Document::stack` before
    /// the first line's prefix closes it.
    Exited,
}

/// Info used to tokenize a container.
///
/// Practically, these fields are only used for list items.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ContainerState {
    /// Kind.
    pub kind: Container,
    /// Whether the first line was blank.
    pub blank_initial: bool,
    /// Size.
    pub size: usize,
    /// Whether the closing line was seen, after which the container ends.
    pub closed: bool,
    /// Cross-tile lifecycle of this frame.
    pub resume: Resume,
    /// Whether the header of a callout ended with the line before, right
    /// in this container: a lax line after it is the first content of the
    /// callout, as one after a line of a paragraph goes on with it.
    pub headed: bool,
}

/// Multi-line flow construct open across line or tile borders.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum FlowState {
    /// No multi-line flow construct is open across the border.
    #[default]
    Idle,
    /// Open GFM pipe table with fixed column count from its header/delimiter rows.
    Table {
        /// Column count established by the table header and delimiter rows.
        columns: usize,
    },
    /// A row of a table is open: the head row or the delimiter row of a
    /// table that formed, or a row after them. At a border in a line, the
    /// row goes on after it; at the start of a line, the delimiter row is
    /// that line.
    TableRow {
        /// The columns of the table.
        columns: usize,
        /// Which row it is.
        sort: RowSort,
        /// Whether the border is in the text of a cell, which goes on
        /// after it: that cell is none of those before.
        text: bool,
    },
    /// A raw leaf is open: its lines are kept as written.
    Raw(crate::construct::raw_lines::RawLeaf),
    /// Content is open at the border: the line after the border goes on
    /// with its paragraph, or is read as what interrupts it.
    Paragraph,
    /// A leaf of one line is open at a border in that line: the line goes
    /// on after the border with the text of the leaf.
    Line(LineLeaf),
}

impl FlowState {
    /// Whether text is open at the border: that of a paragraph, of a
    /// leaf of one line, or of a cell.
    #[must_use]
    pub fn text(self) -> bool {
        matches!(
            self,
            Self::Paragraph | Self::Line(_) | Self::TableRow { text: true, .. }
        )
    }
}

/// A leaf whose text is in one line.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LineLeaf {
    /// A heading with an opening sequence of this size.
    Heading(u8),
    /// The header of a callout, in its title.
    Title,
}

/// A row of a table, by its place in it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RowSort {
    /// The row of the column names.
    Head,
    /// The delimiter row under it.
    Rule,
    /// A row after those.
    Body,
}

/// Where in a line a border between tiles is.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum LinePos {
    /// At the start of the document or after a line ending: the line
    /// after the border starts with what continues its containers.
    #[default]
    LineStart,
    /// In a line: what is after the border goes on with the flow that is
    /// open, in the containers of the line.
    MidLine,
}

/// How to handle a byte.
#[derive(Debug, PartialEq)]
enum ByteAction {
    /// This is a normal byte.
    ///
    /// Includes replaced bytes.
    Normal(u8),
    /// This byte must be ignored.
    Ignore,
    /// This is a new byte.
    Insert(u8),
}

/// Label start kind.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LabelKind {
    /// Label (image) start.
    ///
    /// ```markdown
    /// > | a ![b] c
    ///       ^^
    /// ```
    ///
    /// Construct: [Label start (image)][crate::construct::label_start_image].
    Image,
    /// Label (image) link.
    ///
    /// ```markdown
    /// > | a [b] c
    ///       ^
    /// ```
    ///
    /// Construct: [Label start (link)][crate::construct::label_start_link].
    Link,
    /// GFM: Label (footnote) link.
    ///
    /// ```markdown
    /// > | a [^b] c
    ///       ^^
    /// ```
    ///
    /// Construct: [GFM: Label start (footnote)][crate::construct::label_start_footnote].
    Footnote,
    /// GFM: Label (footnote) link, not matching a footnote definition, so
    /// handled as a label (link) start.
    ///
    /// ```markdown
    /// > | a [^b](c) d
    ///       ^^
    /// ```
    ///
    /// Construct: [Label end][crate::construct::label_end].
    UndefinedFootnote,
    /// Label (note) start.
    ///
    /// ```markdown
    /// > | a ^[b] c
    ///       ^^
    /// ```
    ///
    /// Construct: [Label start (note)][crate::construct::label_start_note].
    Note,
    /// Label (link) start that attributes follow, as a bracketed span.
    ///
    /// ```markdown
    /// > | a [b]{.c} d
    ///       ^
    /// ```
    ///
    /// Construct: [Label end][crate::construct::label_end].
    Span,
    /// Label (link) start whose sections each hold a citation key, as a
    /// citation group.
    ///
    /// ```markdown
    /// > | a [see @b; @c] d
    ///       ^
    /// ```
    ///
    /// Construct: [Label end][crate::construct::label_end].
    Group,
    /// Label (link) start right after a citation key, as the key’s tail;
    /// `fallback` is what it is when the key turns out to be the referent of
    /// a group around it, and `suffix` whether its first section holds no
    /// key: it is the suffix of the key then, and else a citation.
    ///
    /// ```markdown
    /// > | a @b [p. 1] c
    ///          ^
    /// ```
    ///
    /// Construct: [Label end][crate::construct::label_end].
    Tail {
        /// Enter index of the key, where the text of the bracket holds
        /// it: of a key in text before that one, there is none.
        author: Option<usize>,
        /// What the bracket is without the key.
        fallback: Fallback,
        /// Whether its first section is the suffix of the key.
        suffix: bool,
    },
}

/// What a citation tail is when its key is the referent of a group.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fallback {
    /// A shortcut reference.
    Link,
    /// A citation group.
    Group,
    /// Brackets, as text.
    Data,
}

/// Label start, looking for an end.
#[derive(Debug)]
pub struct LabelStart {
    /// Kind of start.
    pub kind: LabelKind,
    /// Indices of where the label starts and ends in `events`.
    pub start: (usize, usize),
    /// A boolean used internally to figure out if a (link) label start can’t
    /// be used anymore (because it would contain another link).
    /// That link start is still looking for a balanced closing bracket though,
    /// so we can’t remove it just yet.
    pub inactive: bool,
    /// What is before the text, when the start is in text before this
    /// one: it has no events here.
    pub outer: Option<Outer>,
}

/// What is between a label start in text before a text and that text.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Outer {
    /// No less bytes than a label would hold of it, and no more than it
    /// is: the text is told what is between a start and it, where that
    /// could be of a label ([`Brackets::lead`]).
    pub reach: usize,
    /// What it holds at the level of the start: what tells whether the
    /// two are a group of citations, a tail, or an inline note, with none
    /// of it read again.
    pub scan: CiteScan,
    /// Whether the start is right after a key, and no `^` is after it:
    /// it could be the tail of that key.
    pub author: bool,
    /// Whether that key is the first of its section in a group or a tail
    /// around the start: the bracket is then what it is with no key
    /// before it.
    pub taken: bool,
}

/// A key right before a label start that no `]` of its text followed,
/// among the keys of the bracket that the start is in.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Author {
    /// A key of its section is before it.
    Rest,
    /// It is the first key of its section, which starts in the text.
    First,
    /// It is the first key of what the text holds of its section, which
    /// starts in text before.
    Open,
    /// It ends the text before the text of the start, which is told of
    /// it: what it is among the keys of its section is told there.
    Ahead,
}

/// The bracket around a text, or around what it has after each `]` that
/// closed a start of text before it, where that is a group of citations
/// or a tail: what it holds up to the text, and whether it is a tail
/// whose first section is the suffix of its key.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Floor {
    pub scan: CiteScan,
    pub suffix: bool,
}

impl Floor {
    /// Whether the section that is open where the text starts, or after
    /// a bracket that it closed (`after`), is of a citation that has its
    /// key: the first section of a tail is, where it is the suffix of
    /// the key before the tail.
    #[must_use]
    pub fn held(self, after: bool) -> bool {
        let scan = if after {
            self.scan.combine(CiteScan::HELD)
        } else {
            self.scan
        };
        scan.open_has_key() || (self.suffix && !scan.has_semi)
    }
}

/// A label start of text before a text, as that text is told of it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Far {
    pub kind: LabelKind,
    pub inactive: bool,
    pub outer: Outer,
}

/// What a `]` of text after a text makes of a label start of it, or what
/// a `]` of a text makes of a start of text before it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Fate {
    /// The node of a label of this kind.
    Formed(LabelKind),
    /// Nothing: the start is text, a marker of this name.
    Shut(Name),
}

/// A label start that no `]` of its text followed.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Open {
    pub kind: LabelKind,
    pub inactive: bool,
    /// Where it ends in the bytes.
    pub end: usize,
    /// How much bytes the text has after it.
    pub rest: usize,
    /// The key right before it, when no `^` is after it.
    pub author: Option<Author>,
}

/// The brackets of a text and those of the text around it: what the text
/// is told, and what it tells.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Brackets {
    /// Told: the label starts that are open before the text, the
    /// outermost first, as much of them as the text is thought to close.
    pub far: Vec<Far>,
    /// Told: the text of the paragraph right before the text, from the
    /// outermost start of `far` that is a label or less before the text:
    /// what the label of each such start holds before the text.
    pub lead: Vec<u8>,
    /// Told: what a `]` of text after makes of each label start that no
    /// `]` of the text followed, by its place among those.
    pub fates: Vec<Option<Fate>>,
    /// Told: whether the text is one of the texts of a paragraph, and
    /// tells what its stretches hold.
    pub tells: bool,
    /// Told: the group or the tail that the text is in, after each start
    /// of text before that it closes, when the text has a `;` of it or
    /// the first key of a section of it.
    pub floor: Option<Floor>,
    /// Told: whether a link is around the text, from a start of text
    /// before it to a `]` of text after it.
    pub linked: bool,
    /// Told: that a key ends the text right before the text, so that a
    /// bracket that starts the text could be its tail, and whether that
    /// key is the first of its section in a group or a tail around it:
    /// the bracket is then what it is with no key.
    pub tailed: Option<bool>,
    /// Tells: that the bracket that starts the text is the tail of the
    /// key that ends the text before it, and whether its first section
    /// is the suffix of that key.
    pub heads: Option<bool>,
    /// Tells: whether the innermost node that goes on from the text
    /// before has none of its delimiters there, the cite of a key that
    /// ends that text; and whether the innermost that goes on in the
    /// text after has none of them here, the cite of the key that ends
    /// this text.
    pub mute: (bool, bool),
    /// Tells: the key that ends the text, past spaces and tabs, with no
    /// start of the text open after it: a bracket that starts the text
    /// after could be its tail. What a tail makes of it is the last of
    /// `fates`, after those of the starts that are open.
    pub author: Option<Author>,
    /// Tells: what each `]` that closed a start of text before made of
    /// it, the innermost start first.
    pub made: Vec<Fate>,
    /// Tells: what the label of each `]` that closed a start of text
    /// before is looked up as, by where the `]` is: the text holds the
    /// end of that label, and not its start.
    pub ids: Vec<(usize, String)>,
    /// Tells: how much `]` found no start, of the text or before it.
    pub lone: usize,
    /// Tells: the label starts that no `]` of the text followed.
    pub open: Vec<Open>,
    /// Tells: how much starts of text before the text were closed when
    /// the last link formed that leaves no start below it one: those
    /// that are open still are none, down to the innermost inline note.
    pub marks: Option<usize>,
    /// Tells: whether what a link of the text is turns on the label
    /// starts that are open before it, with none of the text open: a
    /// link with no brackets is none in an open label, and ends at a `]`
    /// that could close one.
    pub turns: bool,
    /// Tells: what each stretch of the text holds at its level, in the
    /// order of the text: the stretch up to each `]` that closed a start
    /// of text before, from the `]` before it, then the one from the last
    /// of those to the first start that is open, and the one after each
    /// such start, to the start after it.
    pub spans: Vec<CiteScan>,
    /// Tells: how much whitespace the text ends with, where it ends in
    /// no start of its own: what a section that ends where the next text
    /// starts does not hold.
    pub rest: usize,
}

/// Valid label.
#[derive(Debug)]
pub struct Label {
    pub kind: LabelKind,
    /// Indices of label start.
    pub start: (usize, usize),
    /// Indices of label end.
    pub end: (usize, usize),
    /// When the start is in text before this one: where what this text
    /// holds of the label starts, and whether the section that is open
    /// there holds a key, of a group or a tail.
    pub outer: Option<(Cursor, bool)>,
}

/// Different kinds of attempts.
#[derive(Debug, PartialEq)]
enum AttemptKind {
    /// Discard what was tokenized when unsuccessful.
    Attempt,
    /// Discard always.
    Check,
}

/// How to handle [`State::Ok`][] or [`State::Nok`][].
#[derive(Debug)]
struct Attempt {
    /// Where to go to when successful.
    ok: State,
    /// Where to go to when unsuccessful.
    nok: State,
    /// Kind of attempt.
    kind: AttemptKind,
    /// If needed, the progress to revert to.
    ///
    /// It is not needed to discard an [`AttemptKind::Attempt`] that has a
    /// `nok` of [`State::Nok`][], because that means it is used in *another*
    /// attempt, which will receive that `Nok`, and has to handle it.
    spot: Option<Spot>,
    /// Where the opener of what is tried ends, once it is whole.
    opener: Option<usize>,
}

/// The internal state of a tokenizer.
///
/// Not to be confused with states from the state machine, this instead is all
/// the information on where we currently are and what’s going on.
#[derive(Clone, Debug)]
struct Spot {
    /// Length of `events`.
    ///
    /// It’s not allowed to remove events, so reverting will just pop stuff off.
    events_len: usize,
    /// Length of the stack.
    ///
    /// It’s not allowed to decrease the stack in an attempt.
    stack_len: usize,
    /// Length of `custom_tokens`.
    custom_len: usize,
    /// Previous code.
    previous: Option<u8>,
    /// Current code.
    current: Option<u8>,
    /// Current place in the file.
    point: Point,
    /// Where the current line starts, past its line ending.
    line_start: Point,
}

/// What a text starts in, and what it ends in: raw text that an opener
/// before it started, and that no construct of the text is a part of
/// until its closer.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum LexMode {
    /// Text, where each construct can start.
    #[default]
    Text,
    /// Code that a run of `size` backticks opened.
    Code { size: usize },
    /// A comment that `%%` opened.
    Comment,
    /// A formula of `form`, which its closer alone ends.
    Formula { form: Form },
    /// A comment that `<!--` opened.
    HtmlComment,
    /// Character data that `<![CDATA[` opened.
    Cdata,
    /// An instruction that `<?` opened.
    Instruction,
}

impl LexMode {
    /// The name of what raw text of this sort holds, as it is written.
    #[must_use]
    pub fn data(self) -> Name {
        match self {
            LexMode::Text => Name::Data,
            LexMode::Code { .. } => Name::CodeTextData,
            LexMode::Comment => Name::CommentText,
            LexMode::Formula { .. } => Name::FormulaText,
            LexMode::HtmlComment | LexMode::Cdata | LexMode::Instruction => Name::HtmlTextData,
        }
    }

    /// What raw text holds of `bytes`, which none of its closers is in,
    /// whatever opened it: the spaces and tabs that start a line are the
    /// paragraph's, each line ending is one, and the rest of each line is
    /// what the raw text holds as it is written ([`Name::Data`] here,
    /// [`LexMode::data`] in the raw text). `start` tells that the bytes
    /// start a line. Each part is told by where it ends.
    #[must_use]
    pub fn held(bytes: &[u8], start: bool) -> Vec<(usize, Name)> {
        let mut out = vec![];
        let mut start = start;
        let mut at = 0;
        while at < bytes.len() {
            let mut end = at;
            if start {
                while matches!(bytes.get(end), Some(b'\t' | b' ')) {
                    end += 1;
                }
                if end > at {
                    out.push((end, Name::SpaceOrTab));
                }
            }
            let from = end;
            while bytes
                .get(end)
                .is_some_and(|byte| !matches!(byte, b'\n' | b'\r'))
            {
                end += 1;
            }
            if end > from {
                out.push((end, Name::Data));
            }
            if end < bytes.len() {
                // A carriage return and the line feed after it are one.
                end += if bytes[end..].starts_with(b"\r\n") {
                    2
                } else {
                    1
                };
                out.push((end, Name::LineEnding));
            }
            start = true;
            at = end;
        }
        out
    }
}

/// What a line was asked of the text far after where it starts, and what
/// the text told: a tile that read so is read again where the text tells
/// otherwise, and not where bytes that it asked of are others.
#[derive(Clone, Debug)]
pub enum Ask {
    /// Whether the line at `point` is the head row of a table, in the
    /// containers `stack`: the cells of it, when it is. `far` is where
    /// what told so ends.
    Head {
        point: Point,
        interrupt: bool,
        stack: Vec<ContainerState>,
        cells: Option<usize>,
        far: usize,
    },
    /// Whether the marker of the body of a definition is near the line
    /// at `index`, so that the line may be a term. `far` is where what
    /// told so ends.
    Near {
        index: usize,
        near: bool,
        far: usize,
    },
    /// Whether the line from `index` on is a row of no cells, which is
    /// no row. `far` is where the line ends.
    Bare {
        index: usize,
        bare: bool,
        far: usize,
    },
    /// Whether a line from `point` on closes a leaf that the line before
    /// it opens, in the containers `stack` of that line: a line that is
    /// `line`. `last` is where the line starts that told so, which closes
    /// the leaf or is in no such containers, or where the text ends; `far`
    /// is where that line ends.
    Closes {
        point: Point,
        stack: Vec<ContainerState>,
        line: Line,
        found: bool,
        last: usize,
        far: usize,
    },
}

impl Ask {
    /// Where the line starts that was asked of.
    #[must_use]
    pub fn start(&self) -> usize {
        match self {
            Ask::Head { point, .. } | Ask::Closes { point, .. } => point.index,
            Ask::Near { index, .. } | Ask::Bare { index, .. } => *index,
        }
    }

    /// How far the text was asked.
    #[must_use]
    pub fn far(&self) -> usize {
        match self {
            Ask::Head { far, .. }
            | Ask::Near { far, .. }
            | Ask::Bare { far, .. }
            | Ask::Closes { far, .. } => *far,
        }
    }

    /// Whether the text told this what it told `other`.
    #[must_use]
    pub fn same(&self, other: &Self) -> bool {
        match (self, other) {
            (Ask::Head { cells, .. }, Ask::Head { cells: others, .. }) => cells == others,
            (Ask::Near { near, .. }, Ask::Near { near: others, .. }) => near == others,
            (Ask::Bare { bare, .. }, Ask::Bare { bare: others, .. }) => bare == others,
            (Ask::Closes { found, .. }, Ask::Closes { found: others, .. }) => found == others,
            (Ask::Head { .. } | Ask::Near { .. } | Ask::Bare { .. } | Ask::Closes { .. }, _) => {
                false
            }
        }
    }
}

/// The loose ends of a text: what in it text after it could close, and
/// what in it text before it could have opened.
///
/// Each is a set of sorts of markers, one bit per sort. A text whose
/// `offers` meet none of the `shows` of the text after it, and that does
/// not read on, reads the same with that text after it: nothing of the
/// two pairs up.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct SpanEnds {
    /// The markers that could open, and found no partner here.
    pub offers: u64,
    /// The markers that could close, and found no partner here.
    pub shows: u64,
}

impl SpanEnds {
    /// Each sort of run of attention markers ([`SpanEnds::attention`]):
    /// runs of texts pair as each text is, so they tie no texts to be
    /// read as one, and what pairs them is told to each.
    pub const RUNS: u64 = (1 << 6) - 1;
    /// A label start that no `]` followed; a `]` with no start, or with
    /// one in the text before; or a link that a label start of the text
    /// before leaves none.
    pub const LABEL: u64 = 1 << 6;
    /// A construct that a byte refuses read up to the end of the text:
    /// what it is turns on the text after, whatever that is.
    pub const MORE: u64 = 1 << 7;
    /// A citation key that ends the text, or a bracket that starts it:
    /// the bracket after a key is its suffix.
    pub const KEY: u64 = 1 << 24;
    /// A `;` or a citation key that a bracket around the text holds as
    /// its own: where that bracket is a group of citations, each tells
    /// where a citation starts or ends.
    pub const SECTION: u64 = 1 << 40;
    /// How many sorts of runs of backticks there are: a run of this
    /// size or more is one sort.
    const TICKS: usize = 16;
    /// What a construct that the end of the text stopped waits for, and
    /// the text that holds one: `>`, `)`, `]`, `}`, `$`, and `%%`.
    const CHEVRON: u64 = 1 << 25;
    const PAREN: u64 = 1 << 26;
    const SQUARE: u64 = 1 << 27;
    const BRACE: u64 = 1 << 28;
    const DOLLAR: u64 = 1 << 29;
    pub const PERCENT: u64 = 1 << 30;
    /// What a title that the end of the text stopped scans for, by the
    /// marker that opened it: a `"`, a `'`, or a parenthesis. A title
    /// reads each byte but those as it is, so of the text after it what
    /// tells is the first that holds one.
    const TITLE_QUOTE: u64 = 1 << 31;
    const TITLE_APOSTROPHE: u64 = 1 << 32;
    const TITLE_PAREN: u64 = 1 << 33;
    /// What a destination that is not in `<` and `>`, and that the end of
    /// the text stopped, scans for: whitespace, a control, or a
    /// parenthesis. It reads each other byte as it is, so of the text
    /// after it what tells is the first that holds one.
    pub const DEST: u64 = 1 << 58;

    /// What a word that the end of the text cut scans for: a byte that
    /// is no letter and no digit. A text that is cut at both ends and is
    /// all letters and digits shows none, and is to an address around it
    /// what each other such text is; each other text shows it. What the
    /// word and the first text that shows it read as one tells what the
    /// two are: an address that goes on from the word, or one that the
    /// word before it leaves none.
    pub const NAME: u64 = 1 << 41;

    /// Shown by text that was told of the brackets around it: a start
    /// before it that a `]` of it closes, or a link or a group that it is
    /// in. It pairs with nothing: lines that are text again after raw
    /// text held them are found by it, and told anew.
    pub const TOLD: u64 = 1 << 59;
    /// Each loose end that is asked of the text after it: that text is
    /// not read as one with it, but where what it is asked forms. What
    /// scans is asked where the text shows its end, and what waits is
    /// asked of the text right after it, where text after shows what
    /// could end it.
    pub const SCANS: u64 = Self::TITLE_QUOTE
        | Self::TITLE_APOSTROPHE
        | Self::TITLE_PAREN
        | Self::DEST
        | Self::RAWS
        | Self::WAITS
        | Self::NAME;
    /// What raw text that the end of the text stopped scans for: text that
    /// each other construct is no part of, so that the text after it, once
    /// it shows the end, is read from in the raw text ([`LexMode`]).
    pub const RAWS: u64 = (((1 << Self::TICKS) - 1) << 8)
        | Self::PERCENT
        | Self::DOLLARS
        | Self::DOLLAR_CLOSE
        | Self::ROUND
        | Self::BRACKET
        | Self::CLOSE_COMMENT
        | Self::CLOSE_CDATA
        | Self::CLOSE_INSTRUCTION;
    /// What HTML that its closer alone ends, and that the end of the text
    /// stopped, scans for: `-->`, `]]>`, or `?>`.
    pub const CLOSE_COMMENT: u64 = 1 << 37;
    pub const CLOSE_CDATA: u64 = 1 << 38;
    pub const CLOSE_INSTRUCTION: u64 = 1 << 39;
    /// What a formula that the end of the text stopped scans for, by its
    /// form: `$$`, or two backslashes and the bracket that closes it.
    pub const DOLLARS: u64 = 1 << 34;
    pub const ROUND: u64 = 1 << 35;
    pub const BRACKET: u64 = 1 << 36;
    /// What a `$` formula that the end of the text stopped scans for: a
    /// `$` that closes one, not after whitespace, not before a digit, and
    /// not the first of a pair, by the bytes right around it.
    pub const DOLLAR_CLOSE: u64 = 1 << 42;

    /// What a title that `close` closes scans for.
    #[must_use]
    pub fn title(close: u8) -> u64 {
        match close {
            b'"' => Self::TITLE_QUOTE,
            b'\'' => Self::TITLE_APOSTROPHE,
            _ => Self::TITLE_PAREN,
        }
    }

    /// The sort of the attention marker `byte`.
    #[must_use]
    pub fn attention(byte: u8) -> u64 {
        match byte {
            b'*' => 1,
            b'_' => 1 << 1,
            b'~' => 1 << 2,
            b'^' => 1 << 3,
            b'=' => 1 << 4,
            _ => 1 << 5,
        }
    }

    /// The sort of a run of `size` backticks.
    #[must_use]
    pub fn ticks(size: usize) -> u64 {
        1 << (8 + size.clamp(1, Self::TICKS) - 1)
    }

    /// What a construct that starts at `byte`, and that the end of the
    /// text stopped, waits for: each construct that starts there ends in
    /// one of these bytes, so text with none of them leaves it as it is.
    /// One that starts at another byte reads on, whatever comes. Code
    /// waits for a run of its size, which its marker tells.
    #[must_use]
    pub fn waits(byte: u8) -> u64 {
        match byte {
            b'`' => 0,
            b'<' => Self::CHEVRON,
            b'(' => Self::PAREN,
            b'[' | b'^' => Self::SQUARE,
            b'{' | b'@' => Self::BRACE,
            b'$' => Self::DOLLAR,
            b'%' => Self::PERCENT,
            b']' | b'!' => Self::PAREN | Self::SQUARE | Self::BRACE,
            b':' => Self::SQUARE | Self::BRACE,
            b'\\' => Self::PAREN | Self::SQUARE,
            _ => Self::MORE,
        }
    }

    /// What the bytes of a text show, whatever they are read as: each run
    /// of backticks could close code that a run of its size opened before,
    /// and each byte that ends a construct could end one that waits.
    #[must_use]
    pub fn lexical(bytes: &[u8]) -> u64 {
        let mut shows = 0;
        let mut size = 0;
        let mut before = 0;
        let mut last = [0; 2];
        let mut slashes = 0;
        for byte in bytes.iter().copied().chain([0]) {
            let pair = before == byte;
            let two = last;
            last = [two[1], byte];
            before = byte;
            // Two backslashes or more are right before the byte.
            let escaped = slashes > 1;
            slashes = if byte == b'\\' { slashes + 1 } else { 0 };
            if byte == b'`' {
                size += 1;
                continue;
            }
            if size > 0 {
                shows |= Self::ticks(size);
                size = 0;
            }
            shows |= match byte {
                b'>' if two == *b"--" => Self::CHEVRON | Self::CLOSE_COMMENT,
                b'>' if two == *b"]]" => Self::CHEVRON | Self::CLOSE_CDATA,
                b'>' if two[1] == b'?' => Self::CHEVRON | Self::CLOSE_INSTRUCTION,
                b'>' => Self::CHEVRON,
                b'(' => Self::TITLE_PAREN | Self::DEST,
                b')' if escaped => Self::PAREN | Self::TITLE_PAREN | Self::ROUND | Self::DEST,
                b')' => Self::PAREN | Self::TITLE_PAREN | Self::DEST,
                0x01..=0x20 | 0x7F => Self::DEST,
                b']' if escaped => Self::SQUARE | Self::BRACKET,
                b']' => Self::SQUARE,
                b'}' => Self::BRACE,
                b'$' if pair => Self::DOLLAR | Self::DOLLARS,
                b'$' => Self::DOLLAR,
                b'%' if pair => Self::PERCENT,
                b'"' => Self::TITLE_QUOTE,
                b'\'' => Self::TITLE_APOSTROPHE,
                _ => 0,
            };
        }
        if shows & Self::DOLLAR != 0 && Self::closes_dollar(bytes) {
            shows |= Self::DOLLAR_CLOSE;
        }
        shows
    }

    /// Whether `bytes` hold a `$` that closes a `$` formula, as the body
    /// of one reads them: a `\` holds the punctuation after it, so an odd
    /// count of them right before a run of `$` holds its first; each `$`
    /// of the run that is left but the last is the first of a pair; and
    /// the last closes where no digit is after it, and no whitespace is
    /// right before it where it is the run alone. The bytes start a line,
    /// or where a line is cut, which no `$` is right after: what is before
    /// them is whitespace, as a `$` formula reads it.
    fn closes_dollar(bytes: &[u8]) -> bool {
        let mut at = 0;
        while let Some(found) = bytes[at..].iter().position(|byte| *byte == b'$') {
            let start = at + found;
            let end = start
                + bytes[start..]
                    .iter()
                    .take_while(|byte| **byte == b'$')
                    .count();
            at = end;
            if bytes.get(end).is_some_and(u8::is_ascii_digit) {
                continue;
            }
            let slashes = bytes[..start]
                .iter()
                .rev()
                .take_while(|byte| **byte == b'\\')
                .count();
            let size = end - start;
            let closes = if slashes % 2 == 1 {
                // A `$` is right before the rest: no whitespace.
                let left = size - 1;
                left % 2 == 1
            } else {
                let white = slashes == 0
                    && start
                        .checked_sub(1)
                        .is_none_or(|before| matches!(bytes[before], b'\t' | b'\n' | b'\r' | b' '));
                size % 2 == 1 && (size > 1 || !white)
            };
            if closes {
                return true;
            }
        }
        false
    }

    /// What a construct that the end of the text stopped waits for, of
    /// each sort but `%%`, where each byte after could turn it: it is
    /// asked of the text right after it.
    pub const WAITS: u64 = Self::CHEVRON | Self::PAREN | Self::SQUARE | Self::BRACE | Self::DOLLAR;

    /// The ends of this text and of `other`, a text of its own.
    #[must_use]
    pub fn with(self, other: Self) -> Self {
        Self {
            offers: self.offers | other.offers,
            shows: self.shows | other.shows,
        }
    }
}

/// Whether a construct that did not form could still have: the one rule
/// that tells an unclosed marker from literal text.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Miss {
    /// The input ended while the construct could still complete.
    Exhausted,
    /// The byte at `at` made completion impossible.
    Refused {
        /// Index of that byte.
        at: usize,
    },
}

/// The construct tried last that did not form, after it read a byte.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Missed {
    /// Where it started.
    pub start: usize,
    /// Where its opener ends, when it read all of it: a construct that
    /// stopped in its opener has none.
    pub opener: Option<usize>,
    /// Whether it could still have formed.
    pub miss: Miss,
    /// Whether what stopped it scans: it waits for what it scans for
    /// alone.
    pub scans: bool,
}

impl Missed {
    /// The marker the bytes at the start are, as text: the opener of a
    /// construct that the end of the input stopped is unclosed, and what a
    /// byte refused, or what did not come to a whole opener, is literal.
    pub fn marker(&self) -> (usize, Name) {
        match (self.opener, self.miss) {
            (Some(end), Miss::Exhausted) => (end, Name::MarkerUnclosed),
            (Some(end), Miss::Refused { .. }) => (end, Name::MarkerLiteral),
            (None, _) => (self.start + 1, Name::MarkerLiteral),
        }
    }
}

/// Container state of the document tokenizer.
#[derive(Debug, Default)]
pub struct Document<'a> {
    /// Tokenizer of the flow inside the containers.
    pub child: Option<Box<Tokenizer<'a>>>,
    /// State of the child tokenizer.
    pub state: Option<State>,
    /// Stack of currently open containers.
    pub stack: Vec<ContainerState>,
    /// How many open containers continued on this line.
    pub continued: usize,
    /// The open directive (container) whose closing fence this line is, by
    /// its index in `stack`: it ends unless a container inside it goes on
    /// on the line, or flow that is concrete.
    pub closer: Option<usize>,
    /// How many open containers the line went on in so far, each with
    /// what it puts before a line, and with no closing fence of it
    /// there: none before a line starts. A lax line goes on in less than
    /// it leaves open.
    pub went: Option<usize>,
    /// The least such count of the lines before this one.
    pub least: Option<usize>,
    /// Index of the last `data`.
    pub data: Option<usize>,
    /// Container exits by line number.
    pub exits: Vec<Option<Vec<Event>>>,
    /// Whether the previous flow was a paragraph or a definition, so a lazy
    /// line can continue it.
    pub open: bool,
}

impl Document<'_> {
    /// The least count of open containers that a line fed so far went on
    /// in, lax lines and closing fences apart: none when no line started.
    pub fn held(&self) -> Option<usize> {
        match (self.least, self.went) {
            (Some(one), Some(two)) => Some(one.min(two)),
            (one, two) => one.or(two),
        }
    }
}

/// What a line is to its containers, as the document told.
#[derive(Clone, Debug)]
struct LineMarks {
    lazy: bool,
    pierce: bool,
    closing: bool,
    /// [`Ahead::count`] of the line.
    count: usize,
    /// [`Ahead::stack`] of the line.
    stack: Rc<[ContainerState]>,
}

/// State of a lookahead over later lines ([`ahead`][crate::ahead]).
#[derive(Debug, Default)]
pub struct Ahead {
    /// The containers that are open at the current line, set by the
    /// document before it feeds the line to its flow.
    pub stack: Vec<ContainerState>,
    /// How much of them are around the flow of the current line, when it
    /// does not go on with content: a lax line closes the others then.
    pub count: usize,
    /// State a later line is tested with, in a lookahead tokenizer.
    pub test: Option<StateName>,
    /// Whether a later line passed the test, in a lookahead tokenizer.
    pub found: bool,
    /// How many more lines a lookahead tokenizer may try.
    pub lines: usize,
    /// Where the rest of a line starts after its containers, in a
    /// lookahead tokenizer with no test.
    pub rest: Option<Point>,
}

/// Label starts and matched labels of text.
#[derive(Debug, Default)]
pub struct Labels {
    /// Usable label starts.
    pub starts: Vec<LabelStart>,
    /// Unusable label starts.
    pub loose: Vec<(LabelStart, Name)>,
    /// Matched images, links, and footnote calls.
    pub pairs: Vec<Label>,
    /// Brackets whose `]` matched nothing, in the order they close.
    pub shut: Vec<Shut>,
    /// The event index and byte index of the `]` tried last.
    pub close: (usize, usize),
    /// Each `]` that closed a start of text before this one: the index
    /// of its event, and where the text goes on after what it made.
    pub ends: Vec<(usize, Cursor)>,
    /// Where the title markers of the resource tried last are.
    pub quotes: Vec<usize>,
}

/// A bracket whose `]` matched nothing.
///
/// Its `]` starts the data at `end`, after the attempt at it is undone.
#[derive(Debug)]
pub struct Shut {
    /// Enter index of its start.
    pub start: usize,
    /// Event index of the data that starts with its `]`.
    pub end: usize,
    /// Byte index of its `]`.
    pub byte: usize,
}

/// Normalized identifiers defined so far.
#[derive(Debug, Default)]
pub struct Definitions {
    /// Link definitions.
    pub links: Vec<String>,
    /// GFM footnote definitions.
    pub notes: Vec<String>,
}

impl Definitions {
    /// Move all identifiers of `other` into `self`.
    pub fn append(&mut self, other: &mut Definitions) {
        self.notes.append(&mut other.notes);
        self.links.append(&mut other.links);
    }
}

/// A tokenizer itself.
#[allow(clippy::struct_excessive_bools)]
#[derive(Debug)]
pub struct Tokenizer<'a> {
    /// Jump between line endings.
    column_start: Vec<(usize, usize)>,
    /// What each line is to its containers, as the document told when it
    /// fed the line ([`Tokenizer::lazy`], [`Tokenizer::pierce`],
    /// [`Tokenizer::closing`], and the containers of [`Tokenizer::ahead`]),
    /// by its offset from the first line: an attempt that reverts to a
    /// line is at what that line is again.
    line_marks: Vec<Option<LineMarks>>,
    // First line where this tokenizer starts.
    first_line: usize,
    /// Current point after the last line ending (excluding jump).
    line_start: Point,
    /// Track whether the current byte is already consumed (`true`) or expected
    /// to be consumed (`false`).
    ///
    /// Tracked to make sure everything’s valid.
    consumed: bool,
    /// Stack of how to handle attempts.
    attempts: Vec<Attempt>,
    /// Current byte.
    pub current: Option<u8>,
    /// Previous byte.
    pub previous: Option<u8>,
    /// Current relative and absolute place in the file.
    pub point: Point,
    /// Semantic labels.
    pub events: Vec<Event>,
    /// Hierarchy of semantic labels.
    ///
    /// Tracked to make sure everything’s valid.
    pub stack: Vec<Name>,
    /// Edit map, to batch changes.
    pub map: EditMap,
    /// List of resolvers.
    pub resolvers: Vec<ResolveName>,
    /// Shared parsing state across tokenizers.
    pub parse_state: &'a ParseState<'a>,
    /// Container state, used by the document tokenizer.
    pub document: Document<'a>,
    /// Lookahead state, used by the flow tokenizer.
    pub ahead: Ahead,
    /// Label state, used by the text tokenizer.
    pub labels: Labels,
    /// Identifiers this tokenizer defined.
    pub definitions: Definitions,
    /// Semantic definitions probed (hits and misses) by this tokenizer.
    pub probed_defs: Vec<DefKey>,
    /// The definition last asked for, until what is read turns on it.
    asked: Option<DefKey>,
    /// Custom inline tokens matched during this tokenizer pass.
    pub custom_tokens: Vec<(usize, usize, String, bool)>,
    /// Bytes rolled back by failed attempts.
    pub failed_bytes: usize,
    /// Furthest byte offset a lookahead of this tokenizer inspected. Not
    /// rolled back with a failed attempt: what was read was read.
    pub seen: usize,
    /// How far the text was asked what a line is ([`ParseState::line_end`],
    /// [`ParseState::row`]): what was read turns on the bytes up to there,
    /// and none of them was needed in the window.
    pub far: usize,
    /// What was asked of the text past the window, and what it told:
    /// what was read turns on what the text tells so, and on no other
    /// byte up to where it was asked.
    pub asks: Vec<Ask>,
    /// Count of definition lookups this tokenizer made.
    pub lookups: usize,
    /// Markers that are text in bytes the text has not come to, by where
    /// they start: where they end and the name that tells what they could
    /// have been. The data construct reads each as an event of that name.
    pub marks: BTreeMap<usize, (usize, Name)>,
    /// What each bracket of no construct that the text marked is, by where
    /// it starts: the marker of each that the text holds in the end tells
    /// it ([`crate::session::tree::BareBracket`]).
    pub roles: BTreeMap<usize, BareRole>,
    /// The construct tried last, at the furthest start, that did not form.
    pub missed: Option<Missed>,
    /// The loose ends of the text read so far.
    pub ends: SpanEnds,
    /// Set by a construct whose `State::Nok` is passed on now: the input
    /// ended where it could still form. Else a byte refused it.
    miss: Option<Miss>,
    /// What the construct that the end of the input stopped scans for,
    /// when it reads each other byte as it is: none when what stopped
    /// could turn on each byte after.
    awaits: u64,
    /// Where each outermost construct starts that the end of the input
    /// stopped in and that is asked of the text after, and what it waits
    /// for.
    pub stops: Vec<(usize, u64)>,
    /// Where each outermost construct starts whose scan the text after
    /// refuses: it does not go on from `seam`, nor at the end of the input.
    pub bars: Vec<usize>,
    /// Where the text after starts, when it is fed too.
    pub seam: usize,
    /// How far a check that started before `seam` read past it and held:
    /// what it tells of the text before is told by the text after, and
    /// leaves no event.
    pub past: usize,
    /// What the text starts in, and what it ends in.
    pub lex: (LexMode, LexMode),
    /// Where the opener of raw text starts that the text after is known
    /// to close: the raw text goes on to the end of the input.
    pub opens: Option<usize>,
    /// Where the raw text starts that goes on from the text before, and
    /// where the raw text starts that goes on in the text after.
    pub shares: (Option<usize>, Option<usize>),
    /// The runs of attention markers in no construct of the text, as they
    /// are written, and how much whitespace the text has: set where the
    /// text has such a run.
    pub lots: Vec<Lot>,
    pub spaces: Option<usize>,
    /// How those runs pair, where the text around tells: runs of it pair
    /// with runs of this text.
    pub ties: Option<Vec<Pair>>,
    /// How much events at the start of the text enter nodes that the text
    /// before opened, and how much at its end exit nodes that the text
    /// after closes: they hold no bytes, and the text is between them.
    pub halves: (usize, usize),
    /// The brackets of the text and those of the text around it.
    pub brackets: Brackets,
    /// Where each `]` is that found no start, of the text or before it.
    pub lone: BTreeSet<usize>,
    /// Whether we would be interrupting something.
    ///
    /// Used when tokenizing [flow content][crate::construct::flow].
    pub interrupt: bool,
    /// Whether containers cannot “pierce” into the current construct.
    ///
    /// Used when tokenizing [document content][crate::construct::document].
    pub concrete: bool,
    /// Whether this row is piercing into the current construct with more
    /// containers.
    ///
    /// Used when tokenizing [document content][crate::construct::document].
    pub pierce: bool,
    /// Whether this line is lazy: there are less containers than before.
    pub lazy: bool,
    /// Whether the current line closes a container of the flow, so that
    /// nothing on it is the flow’s but its line ending.
    pub closing: bool,
    /// The line a definition marker is due on, after a
    /// [definition term][crate::construct::definition_term]: a definition
    /// body opens there.
    ///
    /// Used when tokenizing [document content][crate::construct::document].
    pub term: Option<usize>,
    /// Whether the first row of a table in the events goes on a row before
    /// them, after a pipe of it: the document of a tile that starts there.
    pub resumed: bool,
    /// An index a construct's check or failed attempt leaves for the attempt
    /// after it: where the check found its construct ends, or what the
    /// attempt read.
    pub mark: usize,
    /// Whether this is the text of a table cell, where each `\\|` is a `|`
    /// before the text is read.
    pub cell: bool,
    /// Multi-line flow construct open across line or tile borders.
    pub flow: FlowState,
    /// Whether the content at the end of the tile goes on after it: its
    /// last line ending is in it, as the line endings before are.
    pub runs_on: bool,
    /// Whether the text is a tile that ends in a leaf with no closing
    /// line, before one more line of it: the line endings at its end are
    /// of the leaf.
    pub more: bool,
    /// Whether the flow starts the document: frontmatter can open at its
    /// first byte.
    pub front: bool,
    /// The raw leaf that was open where the text starts, when the text is
    /// a tile that starts in one: the first lines of it are before.
    pub entered: Option<crate::construct::raw_lines::RawLeaf>,
    /// Whether the text goes on before where it starts here, and after
    /// where it ends here: a tile was cut in its line there, so that end
    /// of it is no end of its line.
    pub seams: (bool, bool),
    /// Whether the text, which is cut in its line where it starts, reads
    /// an address there that the text before could turn: a name that an
    /// `@` follows, which may start in that text, or a literal, which a
    /// word that ends that text leaves none.
    pub led: bool,
    /// Per thing a construct scans for, by a key the construct chooses, the
    /// places a scan for it can start and find none, and where those scans
    /// stop: a construct whose scan does not depend on where it starts reads
    /// a stretch once, not once per start in it.
    barren: BTreeMap<u16, (usize, usize, Miss)>,
    /// Where the scan of the construct that uses `barren` started.
    scan: usize,
    /// The last run of spaces and tabs [`Tokenizer::blank`][] read: where
    /// it was asked from and where it ends.
    run: Option<(usize, usize)>,
    /// Where the bytes fed so far end, and whether no more follow.
    fed: (usize, bool),
    /// How many checks are open: what is read then is undone whatever it
    /// finds.
    checks: usize,
}

impl<'a> Tokenizer<'a> {
    /// Create a new tokenizer.
    pub fn new(point: Point, parse_state: &'a ParseState) -> Tokenizer<'a> {
        Tokenizer {
            previous: None,
            current: None,
            // To do: reserve size when feeding?
            column_start: vec![],
            line_marks: vec![],
            first_line: point.line,
            line_start: point.clone(),
            consumed: true,
            attempts: vec![],
            point,
            stack: vec![],
            events: vec![],
            parse_state,
            document: Document::default(),
            ahead: Ahead::default(),
            resumed: false,
            labels: Labels::default(),
            definitions: Definitions::default(),
            probed_defs: vec![],
            asked: None,
            custom_tokens: vec![],
            failed_bytes: 0,
            seen: 0,
            far: 0,
            asks: Vec::new(),
            lookups: 0,
            marks: BTreeMap::new(),
            roles: BTreeMap::new(),
            missed: None,
            ends: SpanEnds::default(),
            miss: None,
            awaits: 0,
            stops: Vec::new(),
            bars: Vec::new(),
            seam: usize::MAX,
            past: 0,
            lex: (LexMode::Text, LexMode::Text),
            opens: None,
            shares: (None, None),
            lots: Vec::new(),
            spaces: None,
            ties: None,
            halves: (0, 0),
            brackets: Brackets::default(),
            lone: BTreeSet::new(),
            map: EditMap::new(),
            barren: BTreeMap::new(),
            scan: 0,
            run: None,
            fed: (0, false),
            checks: 0,
            interrupt: false,
            pierce: false,
            concrete: false,
            lazy: false,
            closing: false,
            term: None,
            mark: 0,
            cell: false,
            flow: FlowState::Idle,
            runs_on: false,
            more: false,
            front: false,
            entered: None,
            seams: (false, false),
            led: false,
            resolvers: vec![],
        }
    }

    pub fn has_feature(&self, feature: Feature) -> bool {
        self.parse_state.has_feature(feature)
    }

    pub fn has_rule(&self, id: RuleId) -> bool {
        self.parse_state.has_rule(id)
    }

    pub fn fed_end(&self) -> usize {
        self.fed.0
    }

    pub fn advance_to(&mut self, to: (usize, usize)) {
        self.move_to(to);
    }

    pub fn probe_link(&mut self, normalized: &str) -> bool {
        let found = self.ask_link(Some(normalized));
        self.keep_asked();
        found
    }

    /// Whether `normalized` names a link definition, where what is read
    /// may not turn on it: the content is one that asked only once
    /// [`Tokenizer::keep_asked`] says the answer was used. `None` asks for
    /// nothing, and forgets what was asked before.
    pub fn ask_link(&mut self, normalized: Option<&str>) -> bool {
        self.asked = normalized.map(|label| DefKey::LinkRef(label.to_string()));
        normalized.is_some_and(|label| {
            self.lookups += 1;
            self.parse_state.check_link(label)
        })
    }

    /// What is read turned on the answer to the last [`Tokenizer::ask_link`].
    pub fn keep_asked(&mut self) {
        if let Some(asked) = self.asked.take() {
            if !self.probed_defs.contains(&asked) {
                self.probed_defs.push(asked);
            }
        }
    }

    pub fn probe_note(&mut self, normalized: &str) -> bool {
        let key = DefKey::Footnote(normalized.to_string());
        if !self.probed_defs.contains(&key) {
            self.probed_defs.push(key);
        }
        self.lookups += 1;
        self.parse_state.check_note(normalized)
    }

    /// Record that a lookahead inspected the input up to `end_offset`.
    pub fn note_seen(&mut self, end_offset: usize) {
        self.seen = self.seen.max(end_offset);
    }

    /// Record that what a line is was asked of the text up to `end`.
    pub fn note_far(&mut self, end: usize) {
        self.far = self.far.max(end);
    }

    /// How far what this tokenizer or the flow tokenizer it owns read
    /// turns on the text: what it inspected, and what it asked.
    pub fn reach_end(&self) -> usize {
        self.asks().map(Ask::far).fold(self.firm_end(), usize::max)
    }

    /// How far what this tokenizer or the flow tokenizer it owns read
    /// turns on each byte of the text: what it inspected, and what it
    /// asked and kept no answer of.
    pub fn firm_end(&self) -> usize {
        let own = self.seen.max(self.far);
        self.document
            .child
            .as_ref()
            .map_or(own, |child| own.max(child.seen).max(child.far))
    }

    /// What this tokenizer and the flow tokenizer it owns asked of the
    /// text past the window.
    pub fn asks(&self) -> impl Iterator<Item = &Ask> {
        let child = self.document.child.as_ref();
        self.asks
            .iter()
            .chain(child.into_iter().flat_map(|child| &child.asks))
    }

    /// Record what the text told of a line. An answer that the window
    /// holds each byte of turns on those bytes, as what is read does.
    pub fn ask(&mut self, ask: Ask) {
        if ask.far() > self.parse_state.bytes.len() {
            self.asks.push(ask);
        } else {
            self.note_far(ask.far());
        }
    }

    /// Furthest offset this tokenizer or the flow tokenizer it owns inspected.
    pub fn seen_end(&self) -> usize {
        self.document
            .child
            .as_ref()
            .map_or(self.seen, |child| self.seen.max(child.seen))
    }

    /// Start a scan for `key` here: whether it finds none, as a scan for it
    /// from here or earlier that stopped past here did. The `State::Nok`
    /// returned for it then misses as that scan did.
    pub fn scan(&mut self, key: u16) -> bool {
        self.scan = self.point.index;
        let known = self
            .barren
            .get(&key)
            .filter(|(from, to, _)| *from <= self.point.index && self.point.index < *to)
            .map(|(_, _, miss)| *miss);
        if let Some(miss) = known {
            self.miss = Some(miss);
        }
        known.is_some()
    }

    /// Record that the bytes `start..end`, which the text has not come
    /// to, are a marker that is text.
    pub fn mark(&mut self, start: usize, end: usize, name: Name) {
        if start < end {
            self.marks.insert(start, (end, name));
        }
    }

    /// The marker that is text and starts here: where it ends and its
    /// name. One a construct recorded stands before the one the construct
    /// tried last here tells; markers before here are of text that was
    /// read otherwise, and are let go.
    pub fn marker_here(&mut self) -> Option<(usize, Name)> {
        let at = self.point.index;
        while self
            .marks
            .first_key_value()
            .is_some_and(|(start, _)| *start < at)
        {
            self.marks.pop_first();
        }
        // A marker is punctuation: a construct that starts at a letter
        // (a literal autolink) and does not form leaves the letter.
        let mark = self.parse_state.bytes[at].is_ascii_punctuation();
        let tried = self.missed.filter(|missed| mark && missed.start == at);
        let found = self
            .marks
            .remove(&at)
            .or_else(|| tried.map(|missed| missed.marker()));
        // What the end of the text stopped is a loose end of it: code
        // waits for a run of its size, and nothing else refuses it; what
        // else was stopped reads on, but for what scans, which waits for
        // what it scans for alone. A `]` with no start could close.
        match found {
            Some((_, Name::MarkerUnclosed)) if tried.is_none_or(|missed| !missed.scans) => {
                let ticks = self.parse_state.bytes[at..]
                    .iter()
                    .take_while(|byte| **byte == b'`')
                    .count();
                self.ends.offers |= if ticks > 0 {
                    SpanEnds::ticks(ticks)
                } else {
                    SpanEnds::waits(self.parse_state.bytes[at])
                };
            }
            Some((_, Name::MarkerUnmatched)) => self.ends.shows |= SpanEnds::LABEL,
            _ => {}
        }
        found
    }

    /// Whether a recorded marker starts here.
    pub fn marked_here(&self) -> bool {
        self.marks.contains_key(&self.point.index)
    }

    /// The opener of the construct that is tried is whole, and ends here:
    /// when the construct does not form, it is a marker that is text.
    pub fn opened(&mut self) {
        let end = self.point.index;
        if let Some(attempt) = self
            .attempts
            .iter_mut()
            .rev()
            .find(|attempt| attempt.spot.is_some())
        {
            attempt.opener = Some(end);
        }
    }

    /// The opener of the construct that is tried, and that started at
    /// `start`, is whole and ends at `end`. A construct that is a part of
    /// another, with no attempt of its own, is not what is tried: its
    /// opener is none.
    pub fn opened_as(&mut self, start: usize, end: usize) {
        if let Some(attempt) = self
            .attempts
            .iter_mut()
            .rev()
            .find(|attempt| attempt.spot.is_some())
        {
            if attempt
                .spot
                .as_ref()
                .is_some_and(|spot| spot.point.index == start)
            {
                attempt.opener = Some(end);
            }
        }
    }

    /// A construct is at a byte that tells where it ends: where that is
    /// the end of a text that is cut in its line, what it is turns on the
    /// text after. It reads on ([`SpanEnds::MORE`]), and the text after
    /// is asked of it.
    pub fn ends_here(&mut self) {
        if self.current.is_none() {
            self.reads_to(self.point.index);
        }
    }

    /// A construct read the text up to `end` to tell what it is: where
    /// that is the end of a text that is cut in its line, it reads on
    /// ([`Tokenizer::ends_here`]).
    pub fn reads_to(&mut self, end: usize) {
        if self.seams.1 && end >= self.fed_end() {
            self.ends.offers |= SpanEnds::MORE;
        }
    }

    /// The input ended where the construct that is tried could still
    /// form: the `State::Nok` to return for it.
    pub fn exhaust(&mut self) -> State {
        if self.barred() {
            self.refuse();
        } else {
            self.miss = Some(Miss::Exhausted);
        }
        State::Nok
    }

    /// The input ended in a construct that scans for `sort` and reads
    /// each other byte as it is: the `State::Nok` to return for it. Text
    /// after that shows none of `sort` leaves it as it is.
    pub fn exhaust_in(&mut self, sort: u64) -> State {
        let state = self.exhaust();
        if self.exhausted() {
            self.awaits = sort;
        }
        state
    }

    /// The raw text `name` that is open reaches the end of the input.
    /// Whether it goes on in the text after, which it does in `mode`: it
    /// went on from the text before, or the text after is known to close
    /// its opener.
    pub fn share(&mut self, name: Name, mode: LexMode) -> bool {
        let start = self
            .events
            .iter()
            .rev()
            .find(|event| event.kind == Kind::Enter && event.name == name)
            .map(|event| event.point.index);
        if start.is_none() || (start != self.shares.0 && start != self.opens) {
            return false;
        }
        self.shares.1 = start;
        self.lex.1 = mode;
        true
    }

    /// Where the outermost construct that is tried starts.
    pub fn outer(&self) -> Option<usize> {
        self.attempts
            .iter()
            .find_map(|attempt| attempt.spot.as_ref())
            .map(|spot| spot.point.index)
    }

    /// Whether the scan of the construct that is tried is refused here:
    /// the text after the seam is known to refuse it.
    pub fn barred(&self) -> bool {
        !self.bars.is_empty()
            && (self.current.is_none() || self.point.index >= self.seam)
            && self.outer().is_some_and(|start| self.bars.contains(&start))
    }

    /// The `State::Nok` of a construct at a byte it does not go on from:
    /// where that is the end of the input, the construct could still form.
    /// A construct that the end itself refuses returns `State::Nok`.
    pub fn stop(&mut self) -> State {
        if self.current.is_none() || self.barred() {
            self.exhaust()
        } else {
            State::Nok
        }
    }

    /// Whether the `State::Nok` that ended a run is of a construct that
    /// the end of the input stopped: more input could form it.
    pub fn exhausted(&self) -> bool {
        self.miss == Some(Miss::Exhausted)
    }

    /// The `State::Nok` returned now is final: more input does not form
    /// what was tried, though a part of it ran out of input.
    pub fn refuse(&mut self) {
        self.miss = Some(Miss::Refused {
            at: self.point.index.saturating_sub(1),
        });
        self.awaits = 0;
    }

    /// Record the attempt from `spot` that is undone, when it read a
    /// byte: where its opener ends, and whether it could still have
    /// formed. Of the attempts at one start, one that the end of the input
    /// stopped after its opener stands, and of those the widest opener.
    fn miss_from(&mut self, spot: &Spot, opener: Option<usize>) {
        let start = spot.point.index;
        if self.point.index <= start {
            return;
        }
        let miss = self.miss.unwrap_or(Miss::Refused {
            at: self.point.index,
        });
        // What the end of the text stopped is a loose end, whatever it is
        // read as here: it waits for what ends the construct that it is a
        // part of, the outermost one that is tried.
        // What scans waits for what it scans for alone, and what else
        // stopped for what could end such a construct.
        if miss == Miss::Exhausted {
            let outer = self.outer().unwrap_or(start);
            let sort = if self.awaits == 0 {
                // What ends it, or the construct that it is a part of.
                let bytes = self.parse_state.bytes;
                SpanEnds::waits(bytes[outer]) | (SpanEnds::waits(bytes[start]) & SpanEnds::WAITS)
            } else {
                self.awaits
            };
            self.ends.offers |= sort;
            // What reads on is read with the text after; what else
            // stopped is asked of it.
            if sort & SpanEnds::SCANS != 0 {
                // The text is read forward: a start that is known is the
                // last one.
                debug_assert!(
                    self.stops.last().is_none_or(|(start, _)| *start <= outer),
                    "expected stops in the order of the text"
                );
                match self.stops.last_mut().filter(|(start, _)| *start == outer) {
                    Some((_, sorts)) => *sorts |= sort,
                    None => self.stops.push((outer, sort)),
                }
            }
        }
        let new = Missed {
            start,
            opener,
            miss,
            scans: miss == Miss::Exhausted && self.awaits != 0,
        };
        // An unclosed opener stands before a literal one, that before no
        // opener, and of two alike the wider.
        let rank = |missed: &Missed| match (missed.opener, missed.miss) {
            (Some(end), Miss::Exhausted) => (2, end),
            (Some(end), Miss::Refused { .. }) => (1, end),
            (None, _) => (0, 0),
        };
        let known = self.missed.filter(|known| known.start == start);
        let stands = known.is_some_and(|known| rank(&known) >= rank(&new));
        // What an opener that does not stand has past the one that does
        // was written as an opener too: it is a marker that is text.
        if let Some(known) = known {
            let (first, other) = if stands { (known, new) } else { (new, known) };
            if let (Some(end), Some(wide)) = (first.opener, other.opener) {
                self.mark(end, wide, Name::MarkerLiteral);
            }
        }
        if !stands {
            self.missed = Some(new);
        }
    }

    /// Whether the rest of the line is blank: spaces and tabs, then a line
    /// ending or the end; `None` when the bytes fed so far do not tell. A run
    /// is read once, however many containers ask from in it.
    pub fn blank(&mut self) -> Option<bool> {
        let bytes = self.parse_state.bytes;
        let (fed, last) = self.fed;
        let at = self.point.index;
        let end = match self.run {
            Some((from, to)) if from <= at && at <= to => to,
            _ => {
                let mut end = at;
                while end < fed && matches!(bytes[end], b'\t' | b' ') {
                    end += 1;
                }
                self.run = Some((at, end));
                end
            }
        };
        if end < fed {
            Some(matches!(bytes[end], b'\n' | b'\r'))
        } else if last {
            Some(true)
        } else {
            None
        }
    }

    /// After a state returned `state`: what goes on does not miss.
    fn settle(&mut self, state: &State) {
        if matches!(state, State::Next(_) | State::Redo(_)) {
            self.miss = None;
            self.awaits = 0;
        }
    }

    /// Whether a check is open, so that what is read now is undone.
    pub fn tentative(&self) -> bool {
        self.checks > 0
    }

    /// The scan for `key` found none, here: a scan for it from where it
    /// started up to here finds none too, for the same reason.
    pub fn barren(&mut self, key: u16, miss: Miss) {
        let to = self.point.index;
        let from = match self.barren.get(&key) {
            Some((from, end, _)) if *end == to => (*from).min(self.scan),
            _ => self.scan,
        };
        self.barren.insert(key, (from, to, miss));
    }

    /// Register a resolver.
    pub fn register_resolver(&mut self, name: ResolveName) {
        if !self.resolvers.contains(&name) {
            self.resolvers.push(name);
        }
    }

    /// Whether the text is right after the opener of an inline note.
    pub fn at_note_start(&self) -> bool {
        matches!(
            self.labels.starts.last(),
            Some(start) if start.kind == LabelKind::Note
                && start.outer.is_none()
                && self.events[start.start.1].point.index == self.point.index
        )
    }

    /// Whether the text is in the label of a link, image, or footnote call
    /// that is still open: a label start after the innermost note start.
    pub fn in_label(&self) -> bool {
        self.labels
            .starts
            .iter()
            .rev()
            .take_while(|start| start.kind != LabelKind::Note)
            .next()
            .is_some()
    }

    /// Register a resolver, before others.
    pub fn register_resolver_before(&mut self, name: ResolveName) {
        if !self.resolvers.contains(&name) {
            self.resolvers.insert(0, name);
        }
    }

    /// Define a jump between two places.
    ///
    /// This defines to which future index we move after a line ending.
    pub fn define_skip(&mut self, mut point: Point) {
        move_point_back(self, &mut point);

        let at = point.line - self.first_line;
        self.line_set(at, (point.index, point.vs));
        self.marks_set(at);

        // A tokenizer first fed at a later line moves to it.
        if self.point.line < point.line {
            self.move_to((point.index, point.vs));
        } else {
            self.account_for_potential_skip();
        }
    }

    /// Set where the line `at` lines after the first starts.
    ///
    /// A line is at its offset from the first, also when the lines before
    /// it were never started (as a tokenizer fed from a later line, or one
    /// no skip is defined in, which reverts across lines): those hold a
    /// start no move goes back to.
    fn line_set(&mut self, at: usize, info: (usize, usize)) {
        if at < self.column_start.len() {
            self.column_start[at] = info;
        } else {
            self.column_start.resize(at, (0, 0));
            self.column_start.push(info);
        }
    }

    /// Keep what the line `at` lines after the first is to its containers:
    /// what the tokenizer holds now.
    fn marks_set(&mut self, at: usize) {
        if at >= self.line_marks.len() {
            self.line_marks.resize(at + 1, None);
        }
        // Lines in the same containers share them.
        let stack = at
            .checked_sub(1)
            .and_then(|before| self.line_marks[before].as_ref())
            .or(self.line_marks[at].as_ref())
            .filter(|marks| marks.stack[..] == self.ahead.stack[..])
            .map_or_else(
                || Rc::from(&self.ahead.stack[..]),
                |marks| Rc::clone(&marks.stack),
            );
        self.line_marks[at] = Some(LineMarks {
            lazy: self.lazy,
            pierce: self.pierce,
            closing: self.closing,
            count: self.ahead.count,
            stack,
        });
    }

    /// Keep what the line that the tokenizer is at is to its containers,
    /// after a change to it.
    pub fn mark_line(&mut self) {
        self.marks_set(self.point.line - self.first_line);
    }

    /// Keep what `line` is to its containers: what the tokenizer holds
    /// now, of a line that it is not at.
    pub fn mark_at(&mut self, line: usize) {
        self.marks_set(line.saturating_sub(self.first_line));
    }

    /// Whether `line` opens a container, as the document told.
    pub fn pierced(&self, line: usize) -> bool {
        line.checked_sub(self.first_line)
            .and_then(|at| self.line_marks.get(at))
            .is_some_and(|marks| marks.as_ref().is_some_and(|marks| marks.pierce))
    }

    /// Hold what the line that the tokenizer is at is to its containers,
    /// when that was told.
    fn marks_load(&mut self) {
        let at = self.point.line - self.first_line;
        if let Some(Some(marks)) = self.line_marks.get(at) {
            self.lazy = marks.lazy;
            self.pierce = marks.pierce;
            self.closing = marks.closing;
            self.ahead.count = marks.count;
            if self.ahead.stack[..] != marks.stack[..] {
                self.ahead.stack.clear();
                self.ahead.stack.extend_from_slice(&marks.stack);
            }
        }
    }

    /// Increment the current positional info if we’re right after a line
    /// ending, which has a skip defined.
    fn account_for_potential_skip(&mut self) {
        let at = self.point.line - self.first_line;

        if self.point.column == 1 && at != self.column_start.len() {
            self.move_to(self.column_start[at]);
        }
    }

    /// Prepare for a next byte to get consumed.
    fn expect(&mut self, byte: Option<u8>) {
        debug_assert!(self.consumed, "expected previous byte to be consumed");
        self.consumed = false;
        self.current = byte;
    }

    /// Consume the current byte.
    /// Each state function is expected to call this to signal that this code is
    /// used, or call a next function.
    pub fn consume(&mut self) {
        debug_assert!(!self.consumed, "expected code to *not* have been consumed: this might be because `State::Retry(x)` instead of `State::Next(x)` was returned");
        self.move_one();

        self.previous = self.current;
        // While we’re not at eof, it is at least better to not have the
        // same current code as `previous` *and* `current`.
        self.current = None;
        // Mark as consumed.
        self.consumed = true;
    }

    /// Move to the next (virtual) byte.
    fn move_one(&mut self) {
        match byte_action(self.parse_state.bytes, &self.point) {
            ByteAction::Ignore => {
                self.point.index += 1;
            }
            ByteAction::Insert(byte) => {
                self.previous = Some(byte);
                self.point.column += 1;
                self.point.vs += 1;
            }
            ByteAction::Normal(byte) => {
                self.previous = Some(byte);
                self.point.vs = 0;
                self.point.index += 1;

                if byte == b'\n' {
                    self.point.line += 1;
                    self.point.column = 1;

                    let at = self.point.line - self.first_line;
                    if at >= self.column_start.len() {
                        self.line_set(at, (self.point.index, self.point.vs));
                    }

                    self.line_start = self.point.clone();
                    self.marks_load();

                    self.account_for_potential_skip();
                } else if !continues(byte) {
                    self.point.column += 1;
                }
            }
        }
    }

    /// Move (virtual) bytes.
    fn move_to(&mut self, to: (usize, usize)) {
        let (to_index, to_vs) = to;
        while self.point.index < to_index || self.point.index == to_index && self.point.vs < to_vs {
            self.move_one();
        }
    }

    /// Mark the start of a semantic label.
    pub fn enter(&mut self, name: Name) {
        enter_impl(self, name, None);
    }

    /// Enter with a link.
    pub fn enter_link(&mut self, name: Name, link: Link) {
        enter_impl(self, name, Some(link));
    }

    /// Mark the end of a semantic label.
    pub fn exit(&mut self, name: Name) {
        let current = self.stack.pop().expect("cannot close w/o open tokens");

        debug_assert_eq!(current, name, "expected exit event to match current event");

        let previous = self.events.last().expect("cannot close w/o open event");
        let mut point = self.point.clone();

        debug_assert!(
            matches!(current, Name::CodeFenced | Name::FormulaFlow)
                || current != previous.name
                || previous.point.index != point.index
                || previous.point.vs != point.vs,
            "expected non-empty event"
        );

        if VOID_EVENTS.iter().any(|d| d == &name) {
            debug_assert!(
                current == previous.name,
                "expected event to be void, instead of including something"
            );
        }

        // A bit weird, but if we exit right after a line ending, we *don’t* want to consider
        // potential skips.
        if matches!(self.previous, Some(b'\n')) {
            point = self.line_start.clone();
        } else {
            move_point_back(self, &mut point);
        }

        let event = Event {
            kind: Kind::Exit,
            name,
            point,
            link: None,
        };
        self.events.push(event);
    }

    /// Capture the tokenizer progress.
    fn capture(&mut self) -> Spot {
        Spot {
            previous: self.previous,
            current: self.current,
            point: self.point.clone(),
            line_start: self.line_start.clone(),
            events_len: self.events.len(),
            stack_len: self.stack.len(),
            custom_len: self.custom_tokens.len(),
        }
    }

    /// Apply tokenizer progress.
    fn free(&mut self, previous: Spot) {
        self.previous = previous.previous;
        self.current = previous.current;
        self.point = previous.point;
        self.line_start = previous.line_start;
        self.marks_load();
        debug_assert!(
            self.events.len() >= previous.events_len,
            "expected to restore less events than before"
        );
        self.events.truncate(previous.events_len);
        debug_assert!(
            self.stack.len() >= previous.stack_len,
            "expected to restore less stack items than before"
        );
        self.stack.truncate(previous.stack_len);
        self.custom_tokens.truncate(previous.custom_len);
    }

    /// Stack an attempt, moving to `ok` on [`State::Ok`][] and `nok` on
    /// [`State::Nok`][], reverting in both cases.
    pub fn check(&mut self, ok: State, nok: State) {
        // Always capture (and restore) when checking.
        // No need to capture (and restore) when `nok` is `State::Nok`, because the
        // parent attempt will do it.
        let spot = Some(self.capture());
        let attempt = Attempt {
            kind: AttemptKind::Check,
            spot,
            opener: None,
            ok,
            nok,
        };
        self.attempts.push(attempt);
        self.checks += 1;
    }

    /// Stack an attempt, moving to `ok` on [`State::Ok`][] and `nok` on
    /// [`State::Nok`][], reverting in the latter case.
    pub fn attempt(&mut self, ok: State, nok: State) {
        // Always capture (and restore) when checking.
        // No need to capture (and restore) when `nok` is `State::Nok`, because the
        // parent attempt will do it.
        let spot = if nok == State::Nok {
            None
        } else {
            Some(self.capture())
        };

        let attempt = Attempt {
            kind: AttemptKind::Attempt,
            spot,
            opener: None,
            ok,
            nok,
        };
        self.attempts.push(attempt);
    }

    /// Tokenize.
    pub fn push(&mut self, from: (usize, usize), to: (usize, usize), state: State) -> State {
        push_impl(self, from, to, state, false)
    }

    /// Tokenize `from..to` as all there is, ending in [`State::Ok`][] or
    /// [`State::Nok`][], and without resolving.
    pub fn run(&mut self, from: (usize, usize), to: (usize, usize), state: State) -> State {
        push_impl(self, from, to, state, true)
    }

    /// Tokenize `from..to` as all there is, as [`run`][Tokenizer::run]
    /// does, up to the first state that `stops`: what is after it is not
    /// read.
    pub fn run_to(
        &mut self,
        from: (usize, usize),
        to: (usize, usize),
        mut state: State,
        stops: fn(&State) -> bool,
    ) -> State {
        aim(self, from, to.0, true);
        while !stops(&state) && step(self, to, &mut state, true) {}
        self.consumed = true;
        state
    }

    /// Execute queued resolvers and consume `EditMap` into `self.events`.
    pub fn run_resolvers(&mut self) -> Subresult {
        let mut value = Subresult {
            done: false,
            definitions: core::mem::take(&mut self.definitions),
            unsettled: false,
        };
        let resolvers = self.resolvers.split_off(0);
        let mut index = 0;
        while index < resolvers.len() {
            if let Some(mut result) = call_resolve(self, resolvers[index]) {
                value.definitions.append(&mut result.definitions);
                value.unsettled |= result.unsettled;
            }
            index += 1;
        }
        self.map.consume(&mut self.events);
        value
    }

    /// Flush.
    pub fn flush(&mut self, state: State, resolve: bool) -> Subresult {
        let to = (self.point.index, self.point.vs);
        let state = push_impl(self, to, to, state, true);

        debug_assert_eq!(state, State::Ok, "expected a final state");

        if resolve {
            self.run_resolvers()
        } else {
            Subresult {
                done: false,
                definitions: core::mem::take(&mut self.definitions),
                unsettled: false,
            }
        }
    }
}

/// Move back past ignored bytes.
fn move_point_back(tokenizer: &mut Tokenizer, point: &mut Point) {
    while point.index > 0 {
        point.index -= 1;
        let action = byte_action(tokenizer.parse_state.bytes, point);
        if !matches!(action, ByteAction::Ignore) {
            point.index += 1;
            break;
        }
    }
}

/// Enter.
fn enter_impl(tokenizer: &mut Tokenizer, name: Name, link: Option<Link>) {
    let mut point = tokenizer.point.clone();
    move_point_back(tokenizer, &mut point);

    tokenizer.stack.push(name);
    tokenizer.events.push(Event {
        kind: Kind::Enter,
        name,
        point,
        link,
    });
}

/// Run the tokenizer. A run nests in another only for the flow inside the
/// document and the content inside flow, so it is never more than a few
/// deep, whatever the input.
fn push_impl(
    tokenizer: &mut Tokenizer,
    from: (usize, usize),
    to: (usize, usize),
    state: State,
    flush: bool,
) -> State {
    push_steps(tokenizer, from, to, state, flush)
}

/// Start a run of the tokenizer from `from` up to `to`, which is all
/// there is when `flush`.
fn aim(tokenizer: &mut Tokenizer, from: (usize, usize), to: usize, flush: bool) {
    debug_assert!(
        from.0 > tokenizer.point.index
            || (from.0 == tokenizer.point.index && from.1 >= tokenizer.point.vs),
        "cannot move backwards"
    );

    tokenizer.move_to(from);
    if tokenizer.fed != (to, flush) {
        tokenizer.fed = (to, flush);
        tokenizer.run = None;
    }
}

/// Take one step of a run up to `to` from `state`, which is then the
/// state after it. Tells whether the run goes on: it ends where no
/// attempt is left to settle, or at `to` with more to come.
#[inline]
fn step(tokenizer: &mut Tokenizer, to: (usize, usize), state: &mut State, flush: bool) -> bool {
    match *state {
        State::Ok | State::Nok => {
            let Some(attempt) = tokenizer.attempts.pop() else {
                return false;
            };
            if attempt.kind == AttemptKind::Check {
                tokenizer.checks -= 1;
                let seam = tokenizer.seam;
                let from = attempt.spot.as_ref().map(|spot| spot.point.index);
                if *state == State::Ok
                    && tokenizer.point.index > seam
                    && from.is_some_and(|from| from < seam)
                {
                    tokenizer.past = tokenizer.past.max(tokenizer.point.index);
                }
            }
            if attempt.kind == AttemptKind::Check || *state == State::Nok {
                if let Some(spot) = attempt.spot {
                    if attempt.kind == AttemptKind::Attempt && *state == State::Nok {
                        tokenizer.failed_bytes +=
                            tokenizer.point.index.saturating_sub(spot.point.index);
                        tokenizer.miss_from(&spot, attempt.opener);
                    }
                    tokenizer.free(spot);
                }
            }

            tokenizer.consumed = true;

            *state = if *state == State::Ok {
                attempt.ok
            } else {
                attempt.nok
            };
        }
        State::Next(name) => {
            let action = if tokenizer.point.index < to.0
                || (tokenizer.point.index == to.0 && tokenizer.point.vs < to.1)
            {
                Some(byte_action(tokenizer.parse_state.bytes, &tokenizer.point))
            } else if flush {
                None
            } else {
                return false;
            };

            if let Some(ByteAction::Ignore) = action {
                tokenizer.move_one();
            } else {
                let byte = if let Some(ByteAction::Insert(byte) | ByteAction::Normal(byte)) = action
                {
                    Some(byte)
                } else {
                    None
                };

                tokenizer.expect(byte);
                *state = call(tokenizer, name);
                tokenizer.settle(state);
            }
        }
        State::Redo(name) => {
            *state = call(tokenizer, name);
            tokenizer.settle(state);
        }
    }
    true
}

/// Run the tokenizer.
fn push_steps(
    tokenizer: &mut Tokenizer,
    from: (usize, usize),
    to: (usize, usize),
    mut state: State,
    flush: bool,
) -> State {
    aim(tokenizer, from, to.0, flush);

    while step(tokenizer, to, &mut state, flush) {}

    tokenizer.consumed = true;

    if flush {
        debug_assert!(matches!(state, State::Ok | State::Nok), "must be done");
    } else {
        debug_assert!(matches!(state, State::Next(_)), "must have a next state");
    }

    state
}

/// Whether `byte` continues a scalar: columns count scalars, so tab stops
/// fall where characters put them.
pub fn continues(byte: u8) -> bool {
    (0x80..0xC0).contains(&byte)
}

/// Figure out how to handle a byte.
fn byte_action(bytes: &[u8], point: &Point) -> ByteAction {
    if point.index < bytes.len() {
        let byte = bytes[point.index];

        if byte == b'\r' {
            // CRLF.
            if point.index < bytes.len() - 1 && bytes[point.index + 1] == b'\n' {
                ByteAction::Ignore
            }
            // CR.
            else {
                ByteAction::Normal(b'\n')
            }
        } else if byte == b'\t' {
            let remainder = point.column % TAB_SIZE;
            let vs = if remainder == 0 {
                0
            } else {
                TAB_SIZE - remainder
            };

            // On the tab itself, first send it.
            if point.vs == 0 {
                if vs == 0 {
                    ByteAction::Normal(byte)
                } else {
                    ByteAction::Insert(byte)
                }
            } else if vs == 0 {
                ByteAction::Normal(b' ')
            } else {
                ByteAction::Insert(b' ')
            }
        } else {
            ByteAction::Normal(byte)
        }
    } else {
        unreachable!("out of bounds")
    }
}
