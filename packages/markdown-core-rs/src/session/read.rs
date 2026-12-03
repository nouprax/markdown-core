//! Read-only derivations from one [`Snapshot`][crate::session::Snapshot]: text, tokens and per-tile nodes.
//!
//! Nothing here is stored. Every function is a pure projection of the text,
//! block tree and relation index of one snapshot: it mutates nothing, keeps
//! no cache, never reaches the transaction driver, and runs no parse rule, so
//! it leaves every parse counter untouched.

use crate::ast::Bounds;
use crate::session::text::{TextChunks, TextStore};
use crate::session::{SessionError, Unit};

/// Borrowed, read-only access to the text of one snapshot, with every unit
/// conversion (UTF-8 bytes, UTF-16 code units, lines).
///
/// Offsets passed in and returned are UTF-8 bytes unless a [`Unit`] says
/// otherwise; line numbers are 0-based (`0..line_count()`).
#[derive(Clone, Copy, Debug)]
pub struct SourceText<'a> {
    store: &'a TextStore,
}

impl<'a> SourceText<'a> {
    pub(crate) fn new(store: &'a TextStore) -> Self {
        Self { store }
    }

    /// Total length in `unit` (`O(1)`).
    pub fn len(&self, unit: Unit) -> usize {
        self.store.len(unit)
    }

    /// True when the text has no bytes.
    pub fn is_vacant(&self) -> bool {
        self.store.is_vacant()
    }

    /// Count of lines (`O(1)`), at least `1`: one more than the line endings.
    pub fn line_count(&self) -> usize {
        self.store.line_count()
    }

    /// Borrow `bounds` as UTF-8 chunks without copying.
    ///
    /// # Errors
    ///
    /// Returns [`SessionError::OutOfBounds`] or [`SessionError::NotCharBorder`] if invalid.
    pub fn chunks(&self, bounds: Bounds) -> Result<TextChunks<'a>, SessionError> {
        self.store.chunks(bounds)
    }

    /// Copy `bounds` into a `String`.
    ///
    /// # Errors
    ///
    /// Returns [`SessionError::OutOfBounds`] or [`SessionError::NotCharBorder`] if invalid.
    pub fn slice(&self, bounds: Bounds) -> Result<String, SessionError> {
        let mut out = String::with_capacity(bounds.end.saturating_sub(bounds.start));
        for chunk in self.store.chunks(bounds)? {
            out.push_str(chunk);
        }
        Ok(out)
    }

    /// The 0-based line that holds `byte` (`O(log n)`).
    ///
    /// # Errors
    ///
    /// Returns [`SessionError::OutOfBounds`] or [`SessionError::NotCharBorder`] if invalid.
    pub fn line_at(&self, byte: usize) -> Result<usize, SessionError> {
        self.store.line_at(byte)
    }

    /// The byte offset where 0-based `line` starts (`O(log n)`).
    ///
    /// # Errors
    ///
    /// Returns [`SessionError::OutOfBounds`] when `line >= self.line_count()`.
    pub fn line_start(&self, line: usize) -> Result<usize, SessionError> {
        self.store.line_start(line)
    }

    /// Convert a byte offset to an offset in `unit` (`O(log n)`).
    ///
    /// # Errors
    ///
    /// Returns [`SessionError::OutOfBounds`] or [`SessionError::NotCharBorder`] if invalid.
    pub fn to_unit(&self, byte: usize, unit: Unit) -> Result<usize, SessionError> {
        self.store.to_unit(byte, unit)
    }

    /// Convert an offset in `unit` to a byte offset (`O(log n)`).
    ///
    /// # Errors
    ///
    /// Returns [`SessionError::OutOfBounds`] or [`SessionError::NotCharBorder`] if invalid.
    pub fn to_byte(&self, offset: usize, unit: Unit) -> Result<usize, SessionError> {
        self.store.to_byte(offset, unit)
    }

    /// Convert byte `bounds` to bounds in `unit` (`O(log n)`).
    ///
    /// # Errors
    ///
    /// Returns [`SessionError::OutOfBounds`] or [`SessionError::NotCharBorder`] if invalid.
    pub fn bounds_in(&self, bounds: Bounds, unit: Unit) -> Result<Bounds, SessionError> {
        Ok(Bounds::new(
            self.store.to_unit(bounds.start, unit)?,
            self.store.to_unit(bounds.end, unit)?,
        ))
    }
}
