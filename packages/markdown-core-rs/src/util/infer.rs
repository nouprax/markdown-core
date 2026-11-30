//! Infer things from events.
//!
//! Used by the compiler to the canonical AST.

use crate::ast::Flow;
use crate::event::{Event, Kind, Name};

/// Figure out if a list is spread or not.
///
/// When `include_items: true` is passed, infers whether the list as a whole
/// is “loose”.
/// `exits` holds the exit index of each enter: what is in the blocks of the
/// items is passed over, so a list costs its own events, not those of the
/// lists in it.
pub fn list_loose(
    events: &[Event],
    exits: &[usize],
    mut index: usize,
    include_items: bool,
) -> bool {
    let mut balance = 0;
    // A blank line between items, which is one when an item follows it.
    let mut blank = false;
    let name = &events[index].name;
    debug_assert!(
        matches!(name, Name::ListOrdered | Name::ListUnordered),
        "expected list"
    );

    while index < events.len() {
        let event = &events[index];

        if event.kind == Kind::Enter {
            balance += 1;

            if balance == 2
                && event.name == Name::ListItem
                && (blank || (include_items && list_item_loose(events, exits, index)))
            {
                return true;
            }
            // In a block of an item: to its exit.
            if balance > 2 {
                index = exits[index] + 1;
                balance -= 1;
                continue;
            }
        } else {
            balance -= 1;

            // The line ending of a line that holds something of an item,
            // which is not blank: a bare item, a quote that holds only its
            // prefix, a list in it that ended on the line.
            //
            // ```markdown
            // > | -␊
            //      ^
            // > | * >␊
            //        ^
            //   | - a
            // ```
            if balance == 1 && event.name == Name::BlankLineEnding && !filled(events, index - 2) {
                blank = true;
            }

            // Done.
            if balance == 0 && event.name == *name {
                break;
            }
        }

        index += 1;
    }

    false
}

/// Figure out if an item is spread or not, with `exits` the exit index of
/// each enter.
pub fn list_item_loose(events: &[Event], exits: &[usize], mut index: usize) -> bool {
    debug_assert!(
        matches!(events[index].name, Name::ListItem),
        "expected list item"
    );
    let mut balance = 0;
    // A blank line between blocks of the item, which is one when a block
    // follows it: blank lines that end the item are not.
    let mut blank = false;

    while index < events.len() {
        let event = &events[index];

        if event.kind == Kind::Enter {
            balance += 1;
            if blank && balance == 2 && !between(event.name) {
                return true;
            }
            // In a block of the item: to its exit.
            if balance > 2 {
                index = exits[index] + 1;
                balance -= 1;
                continue;
            }
        } else {
            balance -= 1;

            if balance == 1 && event.name == Name::BlankLineEnding {
                // The line ending of a line that holds something of the
                // item, which is not blank: its prefix, or a container in
                // it that ended on the line.
                //
                // ```markdown
                // > | -␊
                //      ^
                // > | - >␊
                //        ^
                // > | - -␊
                //        ^
                //   |   a
                // ```
                if !filled(events, index - 2) {
                    blank = true;
                }
            }

            // Done.
            if balance == 0 && event.name == Name::ListItem {
                break;
            }
        }

        index += 1;
    }

    false
}

/// Whether the line of the event at `index`, back to the line ending
/// before it, holds something of the list or item those events are directly
/// in: anything but whitespace, the prefixes of the quotes around it, and
/// the containers in it themselves.
pub fn filled(events: &[Event], mut index: usize) -> bool {
    // How deep in the containers in it the walk is, and in how many quotes
    // of them, whose prefixes are theirs.
    let mut depth = 0usize;
    let mut quotes = 0usize;
    loop {
        let event = &events[index];
        match event.name {
            Name::LineEnding | Name::BlankLineEnding => return false,
            Name::SpaceOrTab | Name::ContainerIndent => {}
            Name::BlockQuotePrefix | Name::BlockQuoteMarker if quotes == 0 => {}
            Name::BlockQuote
            | Name::DirectiveContainer
            | Name::ListOrdered
            | Name::ListUnordered
            | Name::ListItem => {
                let quote = usize::from(event.name == Name::BlockQuote);
                if event.kind == Kind::Exit {
                    depth += 1;
                    quotes += quote;
                } else if depth == 0 {
                    return false;
                } else {
                    depth -= 1;
                    quotes -= quote;
                }
            }
            _ => return true,
        }
        if index == 0 {
            return false;
        }
        index -= 1;
    }
}

/// Whether a token directly in a list item is none of its blocks.
fn between(name: Name) -> bool {
    matches!(
        name,
        Name::LineEnding
            | Name::BlankLineEnding
            | Name::SpaceOrTab
            | Name::ContainerIndent
            | Name::ListItemPrefix
            // The prefix of a block quote around the list, on a line of
            // the item.
            | Name::BlockQuotePrefix
    )
}

/// Figure out the alignment of a GFM table.
pub fn table_align(events: &[Event], mut index: usize) -> Vec<Flow> {
    debug_assert!(matches!(events[index].name, Name::Table), "expected table");
    let mut in_delimiter_row = false;
    let mut align = vec![];

    while index < events.len() {
        let event = &events[index];

        if in_delimiter_row {
            if event.kind == Kind::Enter {
                // Start of alignment value: set a new column.
                if event.name == Name::TableDelimiterCellValue {
                    align.push(if events[index + 1].name == Name::TableDelimiterMarker {
                        Flow::Left
                    } else {
                        Flow::None
                    });
                }
            } else {
                // End of alignment value: change the column.
                if event.name == Name::TableDelimiterCellValue {
                    if events[index - 1].name == Name::TableDelimiterMarker {
                        let align_index = align.len() - 1;
                        align[align_index] = if align[align_index] == Flow::Left {
                            Flow::Center
                        } else {
                            Flow::Right
                        }
                    }
                }
                // Done!
                else if event.name == Name::TableDelimiterRow {
                    break;
                }
            }
        } else if event.kind == Kind::Enter && event.name == Name::TableDelimiterRow {
            in_delimiter_row = true;
        }

        index += 1;
    }

    align
}
