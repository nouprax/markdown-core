//! The C ABI of the parser: one call parses a source into a wire message
//! (`wire.rs`), which the caller frees with the other.
//!
//! ```c
//! uint8_t *markdown_core_wire_parse(const uint8_t *source, size_t size);
//! void markdown_core_wire_free(uint8_t *message);
//! ```
//!
//! A WebAssembly host, which has no allocator of its own in the module's
//! memory, copies the source into an area `markdown_core_alloc` gives it
//! and hands it back with `markdown_core_release`.

use crate::session::{DialectProfile, Revision, Session, Unit};
use crate::wire;

/// The size of the message at `wire`: the `u32` after its mark.
fn size_of(wire: *const u8) -> usize {
    // SAFETY: a message starts with its mark and its size.
    let size = unsafe { core::slice::from_raw_parts(wire.add(4), 4) };
    u32::from_le_bytes([size[0], size[1], size[2], size[3]]) as usize
}

fn boxed_wire(bytes: Vec<u8>) -> *mut u8 {
    Box::into_raw(bytes.into_boxed_slice()).cast::<u8>()
}

/// Parse `size` bytes at `source`, UTF-8, into one message the caller
/// owns and frees with [`markdown_core_wire_free`].
///
/// # Safety
///
/// `source` points to `size` readable bytes, or `size` is 0.
#[no_mangle]
pub unsafe extern "C" fn markdown_core_wire_parse(source: *const u8, size: usize) -> *mut u8 {
    let bytes = if size == 0 {
        &[][..]
    } else {
        // SAFETY: the caller's contract.
        unsafe { core::slice::from_raw_parts(source, size) }
    };
    let text = String::from_utf8_lossy(bytes);
    boxed_wire(wire::parse(&text))
}

/// Free a message returned by [`markdown_core_wire_parse`],
/// [`markdown_core_session_edit`], [`markdown_core_session_document`], or
/// [`markdown_core_session_text`].
///
/// # Safety
///
/// `wire` is a message returned by one of the wire entry points and has not
/// been freed, or null.
#[no_mangle]
pub unsafe extern "C" fn markdown_core_wire_free(wire: *mut u8) {
    if wire.is_null() {
        return;
    }
    let size = size_of(wire);
    // SAFETY: the message is a boxed slice of `size` bytes.
    drop(unsafe { Box::from_raw(core::ptr::slice_from_raw_parts_mut(wire, size)) });
}

/// An area of `size` bytes, for a host to write a source or edit buffer into.
#[no_mangle]
pub extern "C" fn markdown_core_alloc(size: usize) -> *mut u8 {
    let area = vec![0u8; size.max(1)].into_boxed_slice();
    Box::into_raw(area).cast::<u8>()
}

/// Release an area [`markdown_core_alloc`] gave for `size` bytes.
///
/// # Safety
///
/// `area` is an area `markdown_core_alloc(size)` returned and has not
/// been released.
#[no_mangle]
pub unsafe extern "C" fn markdown_core_release(area: *mut u8, size: usize) {
    // SAFETY: the area is a boxed slice of `size.max(1)` bytes.
    drop(unsafe { Box::from_raw(core::ptr::slice_from_raw_parts_mut(area, size.max(1))) });
}

/// Open an incremental [`Session`] over `size` UTF-8 bytes at `source` using
/// coordinate `unit` (`0` = UTF-8 bytes, `1` = UTF-16 code units).
///
/// Returns null if `size` exceeds `u32::MAX` or `unit` is invalid.
///
/// # Safety
///
/// `source` points to `size` readable bytes, or `size` is 0.
#[no_mangle]
pub unsafe extern "C" fn markdown_core_session_open(
    source: *const u8,
    size: usize,
    unit: u8,
) -> *mut Session {
    if u32::try_from(size).is_err() {
        return core::ptr::null_mut();
    }
    let unit_val = match unit {
        0 => Unit::Utf8,
        1 => Unit::Utf16,
        _ => return core::ptr::null_mut(),
    };
    let bytes = if size == 0 {
        &[][..]
    } else {
        // SAFETY: the caller's contract.
        unsafe { core::slice::from_raw_parts(source, size) }
    };
    let text = String::from_utf8_lossy(bytes);
    let Ok(session) = Session::open_with_unit(&text, DialectProfile::core(), unit_val) else {
        return core::ptr::null_mut();
    };
    Box::into_raw(Box::new(session))
}

/// Release a [`Session`] returned by [`markdown_core_session_open`], or nothing for null.
///
/// # Safety
///
/// `session` was returned by `markdown_core_session_open` and has not been closed, or is null.
#[no_mangle]
pub unsafe extern "C" fn markdown_core_session_close(session: *mut Session) {
    if session.is_null() {
        return;
    }
    // SAFETY: `session` was allocated by `Box::into_raw` in `markdown_core_session_open`.
    drop(unsafe { Box::from_raw(session) });
}

/// Current committed revision number of `session`, or `0` if `session` is null.
///
/// # Safety
///
/// `session` is a live [`Session`] pointer or null.
#[no_mangle]
pub unsafe extern "C" fn markdown_core_session_revision(session: *const Session) -> u64 {
    if session.is_null() {
        return 0;
    }
    // SAFETY: `session` is valid for shared read.
    unsafe { (*session).revision().0 }
}

/// Apply an encoded edit batch (`size` bytes at `edits`) against `base_revision` on `session`,
/// returning a caller-owned `MCB4` diff or failure message freed with [`markdown_core_wire_free`].
///
/// # Safety
///
/// `session` is a live mutable [`Session`] pointer (or null), and `edits` points to `size`
/// readable bytes (or `size` is 0).
#[no_mangle]
pub unsafe extern "C" fn markdown_core_session_edit(
    session: *mut Session,
    base_revision: u64,
    edits: *const u8,
    size: usize,
) -> *mut u8 {
    if session.is_null() {
        return boxed_wire(wire::failure_wire(wire::CLOSED));
    }
    let bytes = if size == 0 {
        &[][..]
    } else {
        // SAFETY: the caller's contract.
        unsafe { core::slice::from_raw_parts(edits, size) }
    };
    let decoded = match wire::decode_edits(bytes) {
        Ok(list) => list,
        Err(err) => return boxed_wire(wire::error_wire(&err)),
    };
    // SAFETY: single-writer caller contract on `session`.
    let sess = unsafe { &mut *session };
    let added: u64 = decoded.iter().map(|e| e.text.len() as u64).sum();
    if (sess.snapshot().len_bytes() as u64)
        .checked_add(added)
        .is_none_or(|sum| sum > u64::from(u32::MAX))
    {
        return boxed_wire(wire::failure_wire(wire::BOUNDS));
    }
    let before = sess.snapshot();
    match sess.submit_edits(Revision(base_revision), &decoded) {
        Ok((after, diff)) => boxed_wire(wire::encode_diff(
            &diff,
            before.source_text(),
            after.source_text(),
            sess.unit(),
        )),
        Err(err) => boxed_wire(wire::error_wire(&err)),
    }
}

/// Materialize `session`'s current document into a caller-owned `MCB4` document message
/// freed with [`markdown_core_wire_free`].
///
/// # Safety
///
/// `session` is a live [`Session`] pointer or null.
#[no_mangle]
pub unsafe extern "C" fn markdown_core_session_document(session: *const Session) -> *mut u8 {
    if session.is_null() {
        return boxed_wire(wire::failure_wire(wire::CLOSED));
    }
    // SAFETY: `session` is valid for shared read.
    let sess = unsafe { &*session };
    let doc = sess.snapshot().materialize_ast();
    boxed_wire(wire::encode(&doc).unwrap_or_else(|| wire::failure_wire(wire::BOUNDS)))
}

/// Export `session`'s current UTF-8 source into a caller-owned `MCB4` text message
/// freed with [`markdown_core_wire_free`].
///
/// # Safety
///
/// `session` is a live [`Session`] pointer or null.
#[no_mangle]
pub unsafe extern "C" fn markdown_core_session_text(session: *const Session) -> *mut u8 {
    if session.is_null() {
        return boxed_wire(wire::failure_wire(wire::CLOSED));
    }
    // SAFETY: `session` is valid for shared read.
    let sess = unsafe { &*session };
    let text = sess.snapshot().text();
    boxed_wire(wire::encode_text(&text))
}
