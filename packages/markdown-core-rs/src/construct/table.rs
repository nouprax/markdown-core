//! GFM: table occurs in the [flow][] content type.
//!
//! ## Grammar
//!
//! Tables form with the following BNF
//! (<small>see [construct][crate::construct] for character groups</small>):
//!
//! ```bnf
//! gfm_table ::= gfm_table_head 0*(eol gfm_table_body_row)
//!
//! ; Restriction: both rows must have the same number of cells.
//! gfm_table_head ::= gfm_table_row eol gfm_table_delimiter_row
//!
//! gfm_table_row ::= ['|'] gfm_table_cell 0*('|' gfm_table_cell) ['|'] *space_or_tab
//! gfm_table_cell ::= *space_or_tab gfm_table_text *space_or_tab
//! gfm_table_text ::= 0*(line - '\\' - '|' | '\\' ['\\' | '|'])
//
//! gfm_table_delimiter_row ::= ['|'] gfm_table_delimiter_cell 0*('|' gfm_table_delimiter_cell) ['|'] *space_or_tab
//! gfm_table_delimiter_cell ::= *space_or_tab gfm_table_delimiter_value *space_or_tab
//! gfm_table_delimiter_value ::= [':'] 1*'-' [':']
//! ```
//!
//! As this construct occurs in flow, like all flow constructs, it must be
//! followed by an eol (line ending) or eof (end of file).
//!
//! The above grammar shows that basically anything can be a cell or a row.
//! The main thing that makes something a row, is that it occurs directly before
//! or after a delimiter row, or after another row.
//!
//! It is not required for a table to have a body: it can end right after the
//! delimiter row.
//!
//! Each column can be marked with an alignment.
//! The alignment marker is a colon (`:`) used before and/or after delimiter row
//! filler.
//! To illustrate:
//!
//! ```markdown
//! | none | left | right | center |
//! | ---- | :--- | ----: | :----: |
//! ```
//!
//! The number of cells in the delimiter row, is the number of columns of the
//! table.
//! Only the head row is required to have the same number of cells.
//! Body rows are not required to have a certain number of cells.
//! For body rows that have less cells than the number of columns of the table,
//! empty cells are injected.
//! When a row has more cells than the number of columns of the table, the
//! superfluous cells are dropped.
//! To illustrate:
//!
//! ```markdown
//! | a | b |
//! | - | - |
//! | c |
//! | d | e | f |
//! ```
//!
//! Yields:
//!
//! ```html
//! <table>
//! <thead>
//! <tr>
//! <th>a</th>
//! <th>b</th>
//! </tr>
//! </thead>
//! <tbody>
//! <tr>
//! <td>c</td>
//! <td></td>
//! </tr>
//! <tr>
//! <td>d</td>
//! <td>e</td>
//! </tr>
//! </tbody>
//! </table>
//! ```
//!
//! Each cell’s text is interpreted as the [text][] content type.
//! That means that it can include constructs such as [attention][attention].
//!
//! The grammar for cells prohibits the use of `|` in them.
//! To use pipes in cells, encode them as a character reference or character
//! escape: `&vert;` (or `&VerticalLine;`, `&verbar;`, `&#124;`, `&#x7c;`) or
//! `\|`.
//!
//! Escapes will typically work, but they are not supported in
//! [code (text)][raw_text] (and formulas).
//! To work around this, GitHub came up with a rather weird “trick”.
//! When inside a table cell *and* inside code, escaped pipes *are* decoded.
//! To illustrate:
//!
//! ```markdown
//! | Name | Character |
//! | - | - |
//! | Left curly brace | `{` |
//! | Pipe | `\|` |
//! | Right curly brace | `}` |
//! ```
//!
//! Yields:
//!
//! ```html
//! <table>
//! <thead>
//! <tr>
//! <th>Name</th>
//! <th>Character</th>
//! </tr>
//! </thead>
//! <tbody>
//! <tr>
//! <td>Left curly brace</td>
//! <td><code>{</code></td>
//! </tr>
//! <tr>
//! <td>Pipe</td>
//! <td><code>|</code></td>
//! </tr>
//! <tr>
//! <td>Right curly brace</td>
//! <td><code>}</code></td>
//! </tr>
//! </tbody>
//! </table>
//! ```
//!
//! > 👉 **Note**: no other character can be escaped like this.
//! > Escaping pipes in code does not work when not inside a table, either.
//!
//! ## HTML
//!
//! GFM tables relate to several HTML elements: `<table>`, `<tbody>`, `<td>`,
//! `<th>`, `<thead>`, and `<tr>`.
//! See
//! [*§ 4.9.1 The `table` element*][html_table],
//! [*§ 4.9.5 The `tbody` element*][html_tbody],
//! [*§ 4.9.9 The `td` element*][html_td],
//! [*§ 4.9.10 The `th` element*][html_th],
//! [*§ 4.9.6 The `thead` element*][html_thead], and
//! [*§ 4.9.8 The `tr` element*][html_tr]
//! in the HTML spec for more info.
//!
//! If the alignment of a column is left, right, or center, a deprecated
//! `align` attribute is added to each `<th>` and `<td>` element belonging to
//! that column.
//! That attribute is interpreted by browsers as if a CSS `text-align` property
//! was included, with its value set to that same keyword.
//!
//! ## Recommendation
//!
//! When authoring markdown with GFM tables, it’s recommended to *always* put
//! pipes around cells.
//! Without them, it can be hard to infer whether the table will work, how many
//! columns there are, and which column you are currently editing.
//!
//! It is recommended to not use many columns, as it results in very long lines,
//! making it hard to infer which column you are currently editing.
//!
//! For larger tables, particularly when cells vary in size, it is recommended
//! *not* to manually “pad” cell text.
//! While it can look better, it results in a lot of time spent realigning
//! everything when a new, longer cell is added or the longest cell removed, as
//! every row then must be changed.
//! Other than costing time, it also causes large diffs in Git.
//!
//! To illustrate, when authoring large tables, it is discouraged to pad cells
//! like this:
//!
//! ```markdown
//! | Alpha bravo charlie |              delta |
//! | ------------------- | -----------------: |
//! | Echo                | Foxtrot golf hotel |
//! ```
//!
//! Instead, use single spaces (and single filler dashes):
//!
//! ```markdown
//! | Alpha bravo charlie | delta |
//! | - | -: |
//! | Echo | Foxtrot golf hotel |
//! ```
//!
//! ## Bugs
//!
//! GitHub’s own algorithm to parse tables contains a bug.
//! This bug is not present in this project.
//! The issue relating to tables is:
//!
//! * [GFM tables: escaped escapes are incorrectly treated as escapes](https://github.com/github/cmark-gfm/issues/277)
//!
//! ## Tokens
//!
//! * [`Table`][Name::Table]
//! * [`TableBody`][Name::TableBody]
//! * [`TableCell`][Name::TableCell]
//! * [`TableCellDivider`][Name::TableCellDivider]
//! * [`TableCellText`][Name::TableCellText]
//! * [`TableDelimiterCell`][Name::TableDelimiterCell]
//! * [`TableDelimiterCellValue`][Name::TableDelimiterCellValue]
//! * [`TableDelimiterFiller`][Name::TableDelimiterFiller]
//! * [`TableDelimiterMarker`][Name::TableDelimiterMarker]
//! * [`TableDelimiterRow`][Name::TableDelimiterRow]
//! * [`TableHead`][Name::TableHead]
//! * [`TableRow`][Name::TableRow]
//! * [`LineEnding`][Name::LineEnding]
//!
//! ## References
//!
//! * [`micromark-extension-gfm-table`](https://github.com/micromark/micromark-extension-gfm-table)
//! * [*§ 4.10 Tables (extension)* in `GFM`](https://github.github.com/gfm/#tables-extension-)
//!
//! [flow]: crate::construct::flow
//! [text]: crate::construct::text
//! [attention]: crate::construct::attention
//! [raw_text]: crate::construct::raw_text
//! [html_table]: https://html.spec.whatwg.org/multipage/tables.html#the-table-element
//! [html_tbody]: https://html.spec.whatwg.org/multipage/tables.html#the-tbody-element
//! [html_td]: https://html.spec.whatwg.org/multipage/tables.html#the-td-element
//! [html_th]: https://html.spec.whatwg.org/multipage/tables.html#the-th-element
//! [html_thead]: https://html.spec.whatwg.org/multipage/tables.html#the-thead-element
//! [html_tr]: https://html.spec.whatwg.org/multipage/tables.html#the-tr-element

use crate::ast::Flow;
use crate::choice::Starts;
use crate::construct::parts::space_or_tab::space_or_tab;
use crate::construct::{document, flow};
use crate::event::{Content, Event, Kind, Link, Name, Point};
use crate::parser::ParseState;
use crate::resolve::Name as ResolveName;
use crate::state::{Name as StateName, State};
use crate::subtokenize::Subresult;
use crate::tokenizer::{Ask, ContainerState, Definitions, FlowState, RowSort, Tokenizer};
use crate::util::{constant::TAB_SIZE, skip::opt_back as skip_opt_back};

/// Bytes this construct can start at.
pub const STARTS: Starts = Starts::Any;

/// Whether a table goes on at this line: a row follows its head or rows,
/// no new container pierces it, and it is no lazy line.
pub fn open(tokenizer: &Tokenizer) -> bool {
    !tokenizer.pierce
        && !tokenizer.lazy
        && (if tokenizer.events.is_empty() {
            matches!(tokenizer.flow, FlowState::Table { .. })
        } else {
            matches!(
                tokenizer.events[skip_opt_back(
                    &tokenizer.events,
                    tokenizer.events.len() - 1,
                    &[Name::LineEnding, Name::SpaceOrTab],
                )]
                .name,
                Name::TableHead | Name::TableRow
            )
        })
}

/// Start of a GFM table.
///
/// If there is a valid table row or table head before, then we try to parse
/// another row.
/// Otherwise, a head is here when this line and the one after it make one:
/// that is told before either is read, so that a row is read as what it is
/// from its first byte, and can end in any of its cells.
///
/// ```markdown
/// > | | a |
///     ^
///   | | - |
/// > | | b |
///     ^
/// ```
fn start(tokenizer: &mut Tokenizer) -> State {
    if open(tokenizer) {
        return State::Redo(StateName::Table(Step::BodyStart));
    }
    let Some(columns) = head(tokenizer) else {
        return State::Nok;
    };
    tokenizer.flow = FlowState::TableRow {
        columns,
        sort: RowSort::Head,
        cells: 0,
        text: false,
    };
    tokenizer.enter(Name::TableHead);
    tokenizer.enter(Name::TableRow);
    State::Redo(StateName::Table(Step::Row))
}

/// The columns of the table whose head row is the line here, when one is:
/// the row has cells, and the line after it, in the containers of this
/// one, is a delimiter row of as much cells.
///
/// What the two lines are is asked of the text ([`ParseState::row`]): a
/// line that is no head row is told so from where it starts, however long
/// it is.
fn head(tokenizer: &mut Tokenizer) -> Option<usize> {
    // A lax line that goes on with content is in each container that is
    // open, as that content is; one that does not closes those it does not
    // continue.
    let stack = if tokenizer.lazy && tokenizer.interrupt {
        &tokenizer.ahead.stack[..]
    } else {
        &tokenizer.ahead.stack[..tokenizer.ahead.count]
    };
    let (point, interrupt) = (&tokenizer.point, tokenizer.interrupt);
    let (cells, far) = head_at(tokenizer.parse_state, point, interrupt, stack);
    let ask = Ask::Head {
        point: point.clone(),
        interrupt,
        stack: stack.to_vec(),
        cells,
        far,
    };
    tokenizer.ask(ask);
    cells
}

/// The cells of the head row that the line at `point` of `text` is, in
/// the containers `stack`, when it is one ([`head`]), and how far the
/// text was asked: `interrupt` tells that the line could go on with
/// content.
pub fn head_at(
    text: &ParseState,
    point: &Point,
    interrupt: bool,
    stack: &[ContainerState],
) -> (Option<usize>, usize) {
    let index = point.index;
    let len = text.end();
    let eol = text.line_end(index);
    // The line ending tells that the row ended.
    let far = (eol + 1).min(len);
    // A line that the text ends in has no delimiter row after it.
    if eol >= len {
        return (None, far);
    }
    // A row that goes on with content takes any indentation.
    let (_, columns) = indent(text, point, eol);
    if !interrupt && columns >= TAB_SIZE {
        return (None, far);
    }
    let Some(cells) = text.row(index, eol).cells() else {
        return (None, far);
    };
    let next =
        eol + 1 + usize::from(text.at(eol) == Some(b'\r') && text.at(eol + 1) == Some(b'\n'));
    if next >= len {
        return (None, far);
    }
    let end = text.line_end(next);
    let far = (end + 1).min(len);
    let start = Point {
        line: point.line + 1,
        column: 1,
        index: next,
        vs: 0,
    };
    let rule = flow_start(text, &start, stack, end).is_some_and(|from| {
        let (_, columns) = indent(text, &from, end);
        columns < TAB_SIZE && text.row(from.index, end).rule_cells() == Some(cells)
    });
    (rule.then_some(cells), far)
}

/// Where the flow of the line at `start` starts, which ends at `end`, when
/// the line is in the containers `stack` and opens none: the containers
/// of the line are read as after a head row, where what may interrupt
/// content may start. A line that the window does not hold is read from
/// the text, as much of it as its containers take.
fn flow_start(
    text: &ParseState,
    start: &Point,
    stack: &[ContainerState],
    end: usize,
) -> Option<Point> {
    let found = |lead: &Tokenizer| {
        let child = lead.document.child.as_ref()?;
        if child.lazy || child.pierce {
            return None;
        }
        Some(lead.events[lead.document.data?].point.clone())
    };
    if end <= text.bytes.len() {
        return found(&document::lead(
            text,
            start,
            stack,
            (true, true, false),
            (end, true),
        ));
    }
    let mut size = LEAD_SIZE;
    loop {
        let to = (start.index + size).min(end);
        let bytes = text.far(start.index, to);
        let part = ParseState {
            bytes: &bytes,
            definitions: Definitions::default(),
            profile: text.profile,
            lookup: None,
            store: None,
        };
        let first = Point {
            index: 0,
            ..start.clone()
        };
        let lead = document::lead(
            &part,
            &first,
            stack,
            (true, true, false),
            (bytes.len(), to == end),
        );
        // The flow starts in the part, or the part is all of the line.
        if lead.document.data.is_some() || to == end {
            return found(&lead).map(|point| Point {
                index: start.index + point.index,
                ..point
            });
        }
        size *= 2;
    }
}

/// How much bytes of a line past the window are read first for its
/// containers.
const LEAD_SIZE: usize = 64;

/// Where the spaces and tabs from `point` end, before `end`, and how much
/// columns they take.
fn indent(text: &ParseState, point: &Point, end: usize) -> (usize, usize) {
    let mut index = point.index;
    let mut column = point.column;
    while index < end {
        match text.at(index) {
            Some(b' ') => column += 1,
            Some(b'\t') => column = ((column - 1) / TAB_SIZE + 1) * TAB_SIZE + 1,
            _ => break,
        }
        index += 1;
    }
    (index, column - point.column)
}

fn blank(byte: u8) -> bool {
    matches!(byte, b'\t' | b' ')
}

/// The alignments that `row` tells, which is a delimiter row, or the
/// cells of one from a pipe to another: each cell is a run of `-` with an
/// optional `:` at either end.
pub(crate) fn rule_flows(row: &[u8]) -> Vec<Flow> {
    row.split(|byte| *byte == b'|')
        .filter_map(|cell| {
            let first = cell.iter().position(|byte| !blank(*byte))?;
            let last = cell.iter().rposition(|byte| !blank(*byte))?;
            Some(match (cell[first] == b':', cell[last] == b':') {
                (false, false) => Flow::None,
                (true, false) => Flow::Left,
                (false, true) => Flow::Right,
                (true, true) => Flow::Center,
            })
        })
        .collect()
}

/// Before a row after the head of a table.
///
/// ```markdown
///   | | a |
///   | | - |
/// > | | b |
///     ^
/// ```
fn body_start(tokenizer: &mut Tokenizer) -> State {
    if tokenizer.lazy || celless(tokenizer) {
        return State::Nok;
    }
    let columns = match tokenizer.flow {
        FlowState::Table { columns } | FlowState::TableRow { columns, .. } => columns,
        _ => 0,
    };
    tokenizer.flow = FlowState::TableRow {
        columns,
        sort: RowSort::Body,
        cells: 0,
        text: false,
    };
    tokenizer.enter(Name::TableRow);
    State::Redo(StateName::Table(Step::Row))
}

/// Whether the line from here is a pipe alone between spaces and tabs: a
/// row of no cells, which is no row (as cmark-gfm reads it).
fn celless(tokenizer: &mut Tokenizer) -> bool {
    let index = tokenizer.point.index;
    let (bare, far) = bare_at(tokenizer.parse_state, index);
    tokenizer.ask(Ask::Bare { index, bare, far });
    bare
}

/// Whether the line of `text` from `index` on is a row of no cells
/// ([`celless`]), and how far the text was asked.
pub fn bare_at(text: &ParseState, index: usize) -> (bool, usize) {
    let eol = text.line_end(index);
    (text.row(index, eol).celless(), (eol + 1).min(text.end()))
}

/// Where a tile starts in a row of a table that is open, after a pipe of
/// it, or at the line of the delimiter row of one.
///
/// ```markdown
/// > | | a | b |
///          ^
/// ```
fn resume(tokenizer: &mut Tokenizer) -> State {
    let FlowState::TableRow { sort, .. } = tokenizer.flow else {
        return State::Redo(StateName::Flow(flow::Step::Start));
    };
    tokenizer.attempt(State::Next(StateName::Flow(flow::Step::After)), State::Nok);
    tokenizer.enter(match sort {
        RowSort::Head | RowSort::Rule => Name::TableHead,
        RowSort::Body => Name::TableRow,
    });
    if sort == RowSort::Head {
        tokenizer.enter(Name::TableRow);
    }
    State::Redo(StateName::Table(if sort == RowSort::Rule {
        Step::Rule
    } else {
        Step::Row
    }))
}

/// At a break in a row: before a cell, between two, or at the end.
///
/// ```markdown
///   | | a |
///   | | - |
/// > | | b |
///     ^
///       ^
///         ^
/// ```
fn row(tokenizer: &mut Tokenizer) -> State {
    match tokenizer.current {
        None | Some(b'\n') => row_end(tokenizer),
        Some(b'\t' | b' ') => {
            tokenizer.enter(Name::SpaceOrTab);
            State::Redo(StateName::Table(Step::RowSpace))
        }
        Some(b'|') => {
            tokenizer.enter(Name::TableCellDivider);
            tokenizer.consume();
            tokenizer.exit(Name::TableCellDivider);
            State::Next(StateName::Table(Step::Row))
        }
        // Anything else is cell content.
        _ => {
            tokenizer.enter(Name::Data);
            State::Redo(StateName::Table(Step::RowData))
        }
    }
}

/// In whitespace of a row.
///
/// ```markdown
///   | | a |
///   | | - |
/// > | | b c |
///        ^
/// ```
fn row_space(tokenizer: &mut Tokenizer) -> State {
    if matches!(tokenizer.current, Some(b'\t' | b' ')) {
        tokenizer.consume();
        State::Next(StateName::Table(Step::RowSpace))
    } else {
        tokenizer.exit(Name::SpaceOrTab);
        State::Redo(StateName::Table(Step::Row))
    }
}

/// Whether a tile can end before the byte that the step `name` is at, in
/// the text of a cell: in its whitespace or in its content, with the row
/// open, to go on in the tile after ([`Step::Resume`]).
pub fn cuts(name: StateName) -> bool {
    matches!(name, StateName::Table(Step::RowSpace | Step::RowData))
}

/// At the end of a row, or where a tile ends in it.
fn row_end(tokenizer: &mut Tokenizer) -> State {
    tokenizer.exit(Name::TableRow);
    let (columns, head) = match tokenizer.flow {
        FlowState::TableRow { columns, sort, .. } => (columns, sort == RowSort::Head),
        _ => (0, false),
    };
    if !head {
        if tokenizer.current.is_some() {
            tokenizer.flow = FlowState::Table { columns };
        }
        tokenizer.register_resolver(ResolveName::Table);
        return State::Ok;
    }
    if tokenizer.current.is_none() {
        return head_end(tokenizer);
    }
    // The containers of the line of the delimiter row are read as what may
    // interrupt content.
    tokenizer.interrupt = true;
    tokenizer.enter(Name::LineEnding);
    tokenizer.consume();
    tokenizer.exit(Name::LineEnding);
    tokenizer.flow = FlowState::TableRow {
        columns,
        sort: RowSort::Rule,
        cells: 0,
        text: false,
    };
    State::Next(StateName::Table(Step::Rule))
}

/// At the end of the head of a table, or where a tile ends in it.
fn head_end(tokenizer: &mut Tokenizer) -> State {
    tokenizer.exit(Name::TableHead);
    tokenizer.register_resolver(ResolveName::Table);
    State::Ok
}

/// In the content of a cell.
///
/// ```markdown
///   | | a |
///   | | - |
/// > | | b |
///       ^
/// ```
fn row_data(tokenizer: &mut Tokenizer) -> State {
    match tokenizer.current {
        None | Some(b'\t' | b'\n' | b' ' | b'|') => {
            tokenizer.exit(Name::Data);
            State::Redo(StateName::Table(Step::Row))
        }
        _ => {
            let name = if tokenizer.current == Some(b'\\') {
                StateName::Table(Step::RowEscape)
            } else {
                StateName::Table(Step::RowData)
            };
            tokenizer.consume();
            State::Next(name)
        }
    }
}

/// After a backslash in the content of a cell.
///
/// ```markdown
///   | | a    |
///   | | ---- |
/// > | | b\-c |
///         ^
/// ```
fn row_escape(tokenizer: &mut Tokenizer) -> State {
    // A backslash before a pipe keeps it in the cell, even after another
    // backslash: the pipe is split before any escape is read.
    match tokenizer.current {
        Some(b'|') => {
            tokenizer.consume();
            State::Next(StateName::Table(Step::RowData))
        }
        _ => State::Redo(StateName::Table(Step::RowData)),
    }
}

/// At the line of the delimiter row.
///
/// ```markdown
///   | | a |
/// > | | - |
///     ^
///   | | b |
/// ```
fn rule(tokenizer: &mut Tokenizer) -> State {
    tokenizer.interrupt = false;
    if tokenizer.current.is_none() {
        // A tile ends between the rows of the head.
        return head_end(tokenizer);
    }
    tokenizer.enter(Name::TableDelimiterRow);
    State::Redo(StateName::Table(Step::RuleBreak))
}

/// At a break in the delimiter row, which is known to be one.
///
/// ```markdown
///   | | a  |
/// > | | :- |
///     ^
///       ^
///          ^
/// ```
fn rule_break(tokenizer: &mut Tokenizer) -> State {
    match tokenizer.current {
        None | Some(b'\n') => {
            tokenizer.exit(Name::TableDelimiterRow);
            if tokenizer.current.is_some() {
                if let FlowState::TableRow { columns, .. } = tokenizer.flow {
                    tokenizer.flow = FlowState::Table { columns };
                }
            }
            head_end(tokenizer)
        }
        Some(b'\t' | b' ') => {
            tokenizer.attempt(State::Next(StateName::Table(Step::RuleBreak)), State::Nok);
            State::Redo(space_or_tab())
        }
        Some(b'|') => {
            tokenizer.enter(Name::TableCellDivider);
            tokenizer.consume();
            tokenizer.exit(Name::TableCellDivider);
            State::Next(StateName::Table(Step::RuleBreak))
        }
        Some(b':') => {
            tokenizer.enter(Name::TableDelimiterMarker);
            tokenizer.consume();
            tokenizer.exit(Name::TableDelimiterMarker);
            State::Next(StateName::Table(Step::RuleBreak))
        }
        _ => {
            tokenizer.enter(Name::TableDelimiterFiller);
            State::Redo(StateName::Table(Step::RuleFiller))
        }
    }
}

/// In the filler of a delimiter cell.
///
/// ```markdown
///   | | a |
/// > | | - |
///       ^
/// ```
fn rule_filler(tokenizer: &mut Tokenizer) -> State {
    if tokenizer.current == Some(b'-') {
        tokenizer.consume();
        State::Next(StateName::Table(Step::RuleFiller))
    } else {
        tokenizer.exit(Name::TableDelimiterFiller);
        State::Redo(StateName::Table(Step::RuleBreak))
    }
}

/// Resolve GFM table.
pub fn resolve(tokenizer: &mut Tokenizer) -> Option<Subresult> {
    let mut index = 0;
    let mut in_first_cell_before_pipe = true;
    // The first row goes on a row before the tile, after a pipe: the first
    // pipe here closes a cell, as one after a pipe does.
    let mut resumed = core::mem::take(&mut tokenizer.resumed);
    let mut in_row = false;
    let mut in_delimiter_row = false;
    let mut last_cell = (0, 0, 0, 0);
    let mut cell = (0, 0, 0, 0);
    let mut after_head_before_first_body_row = false;
    let mut in_table = false;
    let mut last_table_end = 0;
    let mut last_table_has_body = false;

    while index < tokenizer.events.len() {
        let event = &tokenizer.events[index];

        if event.kind == Kind::Enter {
            // Start of head.
            if event.name == Name::TableHead {
                after_head_before_first_body_row = false;

                // Inject previous (body end and) table end.
                if in_table && last_table_end != 0 {
                    flush_table_end(tokenizer, last_table_end, last_table_has_body);
                    last_table_has_body = false;
                    last_table_end = 0;
                }
                in_table = true;

                // Inject table start.
                let enter = Event {
                    kind: Kind::Enter,
                    name: Name::Table,
                    point: tokenizer.events[index].point.clone(),
                    link: None,
                };
                tokenizer.map.add(index, 0, vec![enter]);
            } else if matches!(event.name, Name::TableRow | Name::TableDelimiterRow) {
                in_delimiter_row = event.name == Name::TableDelimiterRow;
                in_row = true;
                in_first_cell_before_pipe = !core::mem::take(&mut resumed);
                last_cell = (0, 0, 0, 0);
                cell = (0, index + 1, 0, 0);

                // Inject table body start.
                if after_head_before_first_body_row {
                    after_head_before_first_body_row = false;
                    last_table_has_body = true;
                    let enter = Event {
                        kind: Kind::Enter,
                        name: Name::TableBody,
                        point: tokenizer.events[index].point.clone(),
                        link: None,
                    };
                    tokenizer.map.add(index, 0, vec![enter]);
                }
            }
            // Cell data.
            else if in_row
                && matches!(
                    event.name,
                    Name::Data | Name::TableDelimiterMarker | Name::TableDelimiterFiller
                )
            {
                in_first_cell_before_pipe = false;

                // First value in cell.
                if cell.2 == 0 {
                    if last_cell.1 != 0 {
                        cell.0 = cell.1;
                        flush_cell(tokenizer, last_cell, in_delimiter_row, None);
                        last_cell = (0, 0, 0, 0);
                    }

                    cell.2 = index;
                }
            } else if event.name == Name::TableCellDivider {
                if in_first_cell_before_pipe {
                    in_first_cell_before_pipe = false;
                } else {
                    if last_cell.1 != 0 {
                        cell.0 = cell.1;
                        flush_cell(tokenizer, last_cell, in_delimiter_row, None);
                    }

                    last_cell = cell;
                    cell = (last_cell.1, index, 0, 0);
                }
            }
        // Exit events.
        } else if event.name == Name::TableHead {
            after_head_before_first_body_row = true;
            last_table_end = index;
        } else if matches!(event.name, Name::TableRow | Name::TableDelimiterRow) {
            in_row = false;
            if in_table {
                last_table_end = index;
            }
            // The text of a cell that the tile ends in goes on to where
            // the tile ends, whatever is there.
            let cut = tokenizer.seams.1
                && event.point.index == tokenizer.point.index
                && tokenizer.events[index - 1].name != Name::TableCellDivider;
            if cut && cell.2 != 0 {
                cell.3 = index - 1;
                tokenizer.events[index - 1].name = Name::Data;
            }
            if last_cell.1 != 0 {
                cell.0 = cell.1;
                flush_cell(tokenizer, last_cell, in_delimiter_row, Some(index));
            } else if cell.1 != 0 {
                flush_cell(tokenizer, cell, in_delimiter_row, Some(index));
            }
        } else if in_row
            && (matches!(
                event.name,
                Name::Data | Name::TableDelimiterMarker | Name::TableDelimiterFiller
            ))
        {
            cell.3 = index;
        }

        index += 1;
    }

    if in_table && last_table_end != 0 {
        flush_table_end(tokenizer, last_table_end, last_table_has_body);
    }

    tokenizer.map.consume(&mut tokenizer.events);
    None
}

/// Generate a cell.
fn flush_cell(
    tokenizer: &mut Tokenizer,
    span: (usize, usize, usize, usize),
    in_delimiter_row: bool,
    row_end: Option<usize>,
) {
    let group_name = if in_delimiter_row {
        Name::TableDelimiterCell
    } else {
        Name::TableCell
    };
    let value_name = if in_delimiter_row {
        Name::TableDelimiterCellValue
    } else {
        Name::TableCellText
    };

    // Insert an exit for the previous cell, if there is one.
    //
    // ```markdown
    // > | | aa | bb | cc |
    //          ^-- exit
    //           ^^^^-- this cell
    // ```
    if span.0 != 0 {
        tokenizer.map.add(
            span.0,
            0,
            vec![Event {
                kind: Kind::Exit,
                name: group_name,
                point: tokenizer.events[span.0].point.clone(),
                link: None,
            }],
        );
    }

    // Insert enter of this cell.
    //
    // ```markdown
    // > | | aa | bb | cc |
    //           ^-- enter
    //           ^^^^-- this cell
    // ```
    tokenizer.map.add(
        span.1,
        0,
        vec![Event {
            kind: Kind::Enter,
            name: group_name,
            point: tokenizer.events[span.1].point.clone(),
            link: None,
        }],
    );

    // Insert text start at first data start and end at last data end, and
    // remove events between.
    //
    // ```markdown
    // > | | aa | bb | cc |
    //            ^-- enter
    //             ^-- exit
    //           ^^^^-- this cell
    // ```
    if span.2 != 0 {
        tokenizer.map.add(
            span.2,
            0,
            vec![Event {
                kind: Kind::Enter,
                name: value_name,
                point: tokenizer.events[span.2].point.clone(),
                link: None,
            }],
        );
        debug_assert_ne!(span.3, 0);

        if !in_delimiter_row {
            tokenizer.events[span.2].link = Some(Link {
                previous: None,
                next: None,
                content: Content::Cell,
            });

            // To do: positional info of the remaining `data` nodes likely have
            // to be fixed.
            if span.3 > span.2 + 1 {
                let a = span.2 + 1;
                let b = span.3 - span.2 - 1;
                tokenizer.map.add(a, b, vec![]);
            }
        }

        tokenizer.map.add(
            span.3 + 1,
            0,
            vec![Event {
                kind: Kind::Exit,
                name: value_name,
                point: tokenizer.events[span.3].point.clone(),
                link: None,
            }],
        );
    }

    // Insert an exit for the last cell, if at the row end.
    //
    // ```markdown
    // > | | aa | bb | cc |
    //                    ^-- exit
    //               ^^^^^^-- this cell (the last one contains two “between” parts)
    // ```
    if let Some(row_end) = row_end {
        tokenizer.map.add(
            row_end,
            0,
            vec![Event {
                kind: Kind::Exit,
                name: group_name,
                point: tokenizer.events[row_end].point.clone(),
                link: None,
            }],
        );
    }
}

/// Generate table end (and table body end).
fn flush_table_end(tokenizer: &mut Tokenizer, index: usize, body: bool) {
    let mut exits = vec![];

    if body {
        exits.push(Event {
            kind: Kind::Exit,
            name: Name::TableBody,
            point: tokenizer.events[index].point.clone(),
            link: None,
        });
    }

    exits.push(Event {
        kind: Kind::Exit,
        name: Name::Table,
        point: tokenizer.events[index].point.clone(),
        link: None,
    });

    tokenizer.map.add(index + 1, 0, exits);
}

/// Steps of this construct.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Step {
    Start,
    BodyStart,
    Resume,
    Row,
    RowSpace,
    RowData,
    RowEscape,
    Rule,
    RuleBreak,
    RuleFiller,
}

impl From<Step> for StateName {
    fn from(step: Step) -> StateName {
        StateName::Table(step)
    }
}

/// Run a step.
pub fn step(tokenizer: &mut Tokenizer, step: Step) -> State {
    match step {
        Step::Start => start(tokenizer),
        Step::BodyStart => body_start(tokenizer),
        Step::Resume => resume(tokenizer),
        Step::Row => row(tokenizer),
        Step::RowSpace => row_space(tokenizer),
        Step::RowData => row_data(tokenizer),
        Step::RowEscape => row_escape(tokenizer),
        Step::Rule => rule(tokenizer),
        Step::RuleBreak => rule_break(tokenizer),
        Step::RuleFiller => rule_filler(tokenizer),
    }
}
