//! Unicode character classes and the reference-label normal form, read from
//! the Unicode 17 tables (`tables.rs`).

use super::tables::{BLOCKS, FOLDS, FOLD_IMAGES, FOLD_LEAVES, FOLD_PAGES, PAGES};

pub const WHITESPACE: u8 = 1 << 0;
pub const PUNCTUATION: u8 = 1 << 1;
pub const SYMBOL: u8 = 1 << 2;
pub const LETTER: u8 = 1 << 3;
pub const NUMBER: u8 = 1 << 4;
pub const MARK: u8 = 1 << 5;
/// The Emoji property, outside ASCII.
pub const EMOJI: u8 = 1 << 6;
/// Nd, the numbers that are decimal digits.
pub const DECIMAL: u8 = 1 << 7;

/// The classes of `char`.
pub fn classes(char: char) -> u8 {
    let scalar = char as usize;
    BLOCKS[PAGES[scalar >> 8] as usize + (scalar & 255)]
}

/// The case fold of `char`, when it has one.
fn fold(char: char) -> Option<&'static str> {
    let scalar = char as usize;
    if scalar >= 1 << 17 {
        return None;
    }
    let number = FOLD_LEAVES[FOLD_PAGES[scalar >> 6] as usize * 64 + (scalar & 63)] as usize;
    if number == 0 {
        return None;
    }
    let entry = FOLDS[number - 1];
    let offset = (((entry >> 17) & 0xFFF) * 2) as usize;
    let size = (entry >> 29) as usize;
    core::str::from_utf8(&FOLD_IMAGES[offset..offset + size]).ok()
}

/// Whether `char` is whitespace: a space, tab, or line ending.
pub fn whitespace(char: char) -> bool {
    matches!(char, ' ' | '\t' | '\n' | '\r')
}

/// The reference-label normal form: case fold, trim whitespace, and collapse
/// each interior whitespace run to one space.
pub fn normalize_label(value: &str) -> String {
    let mut result = String::new();
    let mut space = false;
    for char in value.chars() {
        if whitespace(char) {
            space = !result.is_empty();
            continue;
        }
        if space {
            result.push(' ');
            space = false;
        }
        if char.is_ascii() {
            result.push(char.to_ascii_lowercase());
        } else if let Some(image) = fold(char) {
            result.push_str(image);
        } else {
            result.push(char);
        }
    }
    result
}

/// Whether the fold `entry` of `FOLDS` folds to more than one character:
/// its image is longer than its first character.
const fn folds_wide(entry: u32) -> bool {
    let offset = (((entry >> 17) & 0xFFF) * 2) as usize;
    let size = (entry >> 29) as usize;
    let lead = FOLD_IMAGES[offset];
    let first = if lead < 0x80 {
        1
    } else if lead < 0xE0 {
        2
    } else if lead < 0xF0 {
        3
    } else {
        4
    };
    first < size
}

/// How much folds of `FOLDS` fold to more than one character.
const fn wide_count() -> usize {
    let (mut at, mut count) = (0, 0);
    while at < FOLDS.len() {
        if folds_wide(FOLDS[at]) {
            count += 1;
        }
        at += 1;
    }
    count
}

/// The folds of `FOLDS` to more than one character (`ß` to `ss`), read
/// out of the tables once, when the crate is built.
static WIDE_FOLDS: [u32; wide_count()] = {
    let mut out = [0; wide_count()];
    let (mut at, mut next) = (0, 0);
    while at < FOLDS.len() {
        if folds_wide(FOLDS[at]) {
            out[next] = FOLDS[at];
            next += 1;
        }
        at += 1;
    }
    out
};

/// How much characters the shortest text is that a definition can write
/// as its label and whose reference-label normal form is `norm`, a normal
/// form: a character of it is one, and so is a run of it that one
/// character folds to (`ss`, which `ß` folds to). A space of it is none:
/// a definition can write it as a line ending, which `parts::label` does
/// not count. The least count over the ways to read `norm` as such runs
/// (`O(n)` for the few folds to more than one character, none of which
/// holds a space).
#[must_use]
pub fn shortest_label(norm: &str) -> usize {
    // The least count for each prefix of `norm`, by its end in bytes.
    let mut least: Vec<(usize, usize)> = vec![(0, 0)];
    for (at, char) in norm.char_indices() {
        let end = at + char.len_utf8();
        let step = usize::from(char != ' ');
        let mut best = least.last().map_or(0, |(_, count)| count + step);
        for entry in &WIDE_FOLDS {
            let offset = (((entry >> 17) & 0xFFF) * 2) as usize;
            let image = &FOLD_IMAGES[offset..offset + (entry >> 29) as usize];
            if let Some(start) = end.checked_sub(image.len()) {
                if &norm.as_bytes()[start..end] == image {
                    let found = least.partition_point(|(other, _)| *other < start);
                    if let Some((_, count)) = least.get(found).filter(|(other, _)| *other == start)
                    {
                        best = best.min(count + 1);
                    }
                }
            }
        }
        least.push((end, best));
    }
    least.last().map_or(0, |(_, count)| *count)
}
