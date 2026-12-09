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

/// How much characters the shortest text is whose reference-label normal
/// form is `norm`, a normal form: a character of it is one, and so is a
/// run of it that one character folds to (`ss`, which `ß` folds to). The
/// least count over the ways to read `norm` as such runs (`O(n)` for the
/// few folds to more than one character).
#[must_use]
pub fn shortest_label(norm: &str) -> usize {
    let wide: Vec<&str> = FOLDS
        .iter()
        .filter_map(|entry| {
            let offset = (((entry >> 17) & 0xFFF) * 2) as usize;
            let size = (entry >> 29) as usize;
            core::str::from_utf8(&FOLD_IMAGES[offset..offset + size]).ok()
        })
        .filter(|image| image.chars().nth(1).is_some())
        .collect();
    // The least count for each prefix of `norm`, by its end in bytes.
    let mut least: Vec<(usize, usize)> = vec![(0, 0)];
    for (at, char) in norm.char_indices() {
        let end = at + char.len_utf8();
        let mut best = least.last().map_or(0, |(_, count)| count + 1);
        for image in &wide {
            if let Some(start) = end.checked_sub(image.len()) {
                if norm.is_char_boundary(start) && &norm[start..end] == *image {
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
