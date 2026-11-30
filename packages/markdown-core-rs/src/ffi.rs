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

use crate::wire;

/// The size of the message at `wire`: the `u32` after its mark.
fn size_of(wire: *const u8) -> usize {
    // SAFETY: a message starts with its mark and its size.
    let size = unsafe { core::slice::from_raw_parts(wire.add(4), 4) };
    u32::from_le_bytes([size[0], size[1], size[2], size[3]]) as usize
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
    let wire = wire::parse(&text).into_boxed_slice();
    Box::into_raw(wire).cast::<u8>()
}

/// Free a message [`markdown_core_wire_parse`] returned.
///
/// # Safety
///
/// `wire` is a message `markdown_core_wire_parse` returned and has not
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

/// An area of `size` bytes, for a host to write a source into.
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
