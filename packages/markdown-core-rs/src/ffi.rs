//! The C ABI of the parser: one call parses a source into a wire message
//! (`wire.rs`), which the caller frees with the other.
//!
//! ```c
//! uint8_t *markdown_core_wire_parse(const uint8_t *source, size_t size);
//! void markdown_core_wire_free(uint8_t *message);
//! ```
//!
//! A host that edits holds a session, and reads a revision of it through a
//! held snapshot (`markdown_core_session_snapshot`), which stays as it is
//! while the session moves on and is read from any thread.
//!
//! A WebAssembly host, which has no allocator of its own in the module's
//! memory, copies the source into an area `markdown_core_alloc` gives it
//! and hands it back with `markdown_core_release`.

use crate::ast::Bounds;
use crate::session::{
    DialectProfile, OwnerId, ProfileChoice, ProfileError, Revision, Session, Snapshot, Unit,
};
use crate::wire;
use std::alloc::{alloc_zeroed, dealloc, Layout};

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

/// The alignment of an area of [`markdown_core_alloc`]: that of the widest
/// value a host writes into one (a feature code, a session pointer).
const AREA_ALIGN: usize = 8;

/// The layout of an area of `size` bytes, or `None` for a size no area has.
fn area_fit(size: usize) -> Option<Layout> {
    Layout::from_size_align(size.max(1), AREA_ALIGN).ok()
}

/// An area of `size` zeroed bytes, aligned for any value an entry point
/// reads or writes through a pointer, for a host to write a source, an edit
/// buffer or feature codes into, or to be given a session in. Null when
/// there is no room for it.
#[no_mangle]
pub extern "C" fn markdown_core_alloc(size: usize) -> *mut u8 {
    match area_fit(size) {
        // SAFETY: the fit has a size of at least one byte.
        Some(fit) => unsafe { alloc_zeroed(fit) },
        None => core::ptr::null_mut(),
    }
}

/// Release an area [`markdown_core_alloc`] gave for `size` bytes.
///
/// # Safety
///
/// `area` is an area `markdown_core_alloc(size)` returned and has not
/// been released, or null.
#[no_mangle]
pub unsafe extern "C" fn markdown_core_release(area: *mut u8, size: usize) {
    if area.is_null() {
        return;
    }
    if let Some(fit) = area_fit(size) {
        // SAFETY: the area was made with this fit.
        unsafe { dealloc(area, fit) };
    }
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
        2 => Unit::Utf32,
        _ => return core::ptr::null_mut(),
    };
    let bytes = if size == 0 {
        &[][..]
    } else {
        // SAFETY: the caller's contract.
        unsafe { core::slice::from_raw_parts(source, size) }
    };
    let text = String::from_utf8_lossy(bytes);
    // A byte that is not of the text reads as three.
    if u32::try_from(text.len()).is_err() {
        return core::ptr::null_mut();
    }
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
    // A revision that is not the current one is refused as that, whatever
    // its edits would come to.
    if sess.revision() != Revision(base_revision) {
        return boxed_wire(wire::failure_wire(wire::STALE));
    }
    // The text an edit takes away is at least a byte a unit, so this is
    // no less than the size the edits come to.
    let added: u64 = decoded.iter().map(|e| e.text.len() as u64).sum();
    let taken: u64 = decoded
        .iter()
        .map(|e| e.range.end.saturating_sub(e.range.start) as u64)
        .sum();
    if (sess.snapshot().len_bytes() as u64)
        .saturating_sub(taken)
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

/// A revision a host holds, and the unit its offsets are counted in.
pub struct Held {
    snapshot: Snapshot,
    unit: Unit,
}

/// `size` values at `list`, or none for a size of 0.
///
/// # Safety
///
/// `list` points to `size` readable values, or `size` is 0.
unsafe fn codes<'a>(list: *const u16, size: usize) -> &'a [u16] {
    if size == 0 {
        &[]
    } else {
        // SAFETY: the caller's contract.
        unsafe { core::slice::from_raw_parts(list, size) }
    }
}

/// The profile a host names by the codes of a base and of two feature lists.
///
/// # Safety
///
/// `enable` and `disable` point to `enable_size` and `disable_size`
/// readable `u16` values, or the size is 0.
unsafe fn chosen(
    base: u8,
    enable: *const u16,
    enable_size: usize,
    disable: *const u16,
    disable_size: usize,
) -> Result<DialectProfile, ProfileError> {
    // SAFETY: the caller's contract.
    let (enable, disable) = unsafe { (codes(enable, enable_size), codes(disable, disable_size)) };
    DialectProfile::from_choice(&ProfileChoice::from_codes(base, enable, disable)?)
}

/// Open an incremental [`Session`] as [`markdown_core_session_open`] does,
/// with the profile of `base` (`0` Markdown Core, `1` `CommonMark`), the
/// `enable_size` feature codes at `enable` added to it and the
/// `disable_size` feature codes at `disable` removed from it.
///
/// Writes the session to `out_session` and returns null, or writes null
/// there and returns a caller-owned `MCB4` failure message freed with
/// [`markdown_core_wire_free`]: a refused profile, or a size or a unit out
/// of bounds.
///
/// # Safety
///
/// `source` points to `size` readable bytes, `enable` and `disable` to
/// `enable_size` and `disable_size` readable `u16` values (or the size is
/// 0), and `out_session` to a writable pointer.
#[no_mangle]
pub unsafe extern "C" fn markdown_core_session_open_with_profile(
    source: *const u8,
    size: usize,
    unit: u8,
    base: u8,
    enable: *const u16,
    enable_size: usize,
    disable: *const u16,
    disable_size: usize,
    out_session: *mut *mut Session,
) -> *mut u8 {
    if out_session.is_null() {
        return boxed_wire(wire::failure_wire(wire::BOUNDS));
    }
    // SAFETY: the caller's contract.
    unsafe { *out_session = core::ptr::null_mut() };
    let unit_val = match unit {
        0 => Unit::Utf8,
        1 => Unit::Utf16,
        2 => Unit::Utf32,
        _ => return boxed_wire(wire::failure_wire(wire::BOUNDS)),
    };
    if u32::try_from(size).is_err() {
        return boxed_wire(wire::failure_wire(wire::BOUNDS));
    }
    // SAFETY: the caller's contract.
    let profile = match unsafe { chosen(base, enable, enable_size, disable, disable_size) } {
        Ok(profile) => profile,
        Err(refusal) => return boxed_wire(wire::profile_failure(&refusal)),
    };
    let bytes = if size == 0 {
        &[][..]
    } else {
        // SAFETY: the caller's contract.
        unsafe { core::slice::from_raw_parts(source, size) }
    };
    let text = String::from_utf8_lossy(bytes);
    // A byte that is not of the text reads as three.
    if u32::try_from(text.len()).is_err() {
        return boxed_wire(wire::failure_wire(wire::BOUNDS));
    }
    match Session::open_with_unit(&text, profile, unit_val) {
        Ok(session) => {
            // SAFETY: the caller's contract.
            unsafe { *out_session = Box::into_raw(Box::new(session)) };
            core::ptr::null_mut()
        }
        Err(err) => boxed_wire(wire::error_wire(&err)),
    }
}

/// Read the whole document of `session` under another profile, named as
/// [`markdown_core_session_open_with_profile`] names one, against
/// `base_revision`. Returns a caller-owned `MCB4` diff or failure message
/// freed with [`markdown_core_wire_free`].
///
/// # Safety
///
/// `session` is a live mutable [`Session`] pointer (or null), and `enable`
/// and `disable` point to `enable_size` and `disable_size` readable `u16`
/// values (or the size is 0).
#[no_mangle]
pub unsafe extern "C" fn markdown_core_session_set_profile(
    session: *mut Session,
    base_revision: u64,
    base: u8,
    enable: *const u16,
    enable_size: usize,
    disable: *const u16,
    disable_size: usize,
) -> *mut u8 {
    if session.is_null() {
        return boxed_wire(wire::failure_wire(wire::CLOSED));
    }
    // SAFETY: the caller's contract.
    let profile = match unsafe { chosen(base, enable, enable_size, disable, disable_size) } {
        Ok(profile) => profile,
        Err(refusal) => return boxed_wire(wire::profile_failure(&refusal)),
    };
    // SAFETY: single-writer caller contract on `session`.
    let sess = unsafe { &mut *session };
    let before = sess.snapshot();
    match sess.set_profile(Revision(base_revision), profile) {
        Ok((after, diff)) => boxed_wire(wire::encode_diff(
            &diff,
            before.source_text(),
            after.source_text(),
            sess.unit(),
        )),
        Err(err) => boxed_wire(wire::error_wire(&err)),
    }
}

/// Hold the current revision of `session`: a snapshot that stays as it is
/// while the session is edited, is read from any thread, and is released
/// on any thread with [`markdown_core_snapshot_close`]. `O(1)`. Null for a
/// null session.
///
/// # Safety
///
/// `session` is a live [`Session`] pointer or null.
#[no_mangle]
pub unsafe extern "C" fn markdown_core_session_snapshot(session: *const Session) -> *mut Held {
    if session.is_null() {
        return core::ptr::null_mut();
    }
    // SAFETY: `session` is valid for shared read.
    let sess = unsafe { &*session };
    Box::into_raw(Box::new(Held {
        snapshot: sess.snapshot(),
        unit: sess.unit(),
    }))
}

/// Release a snapshot [`markdown_core_session_snapshot`] returned, or
/// nothing for null.
///
/// # Safety
///
/// `held` was returned by `markdown_core_session_snapshot` and has not been
/// closed, or is null.
#[no_mangle]
pub unsafe extern "C" fn markdown_core_snapshot_close(held: *mut Held) {
    if held.is_null() {
        return;
    }
    // SAFETY: `held` was allocated by `Box::into_raw`.
    drop(unsafe { Box::from_raw(held) });
}

/// The revision `held` is of, or `0` for null.
///
/// # Safety
///
/// `held` is a live snapshot pointer or null.
#[no_mangle]
pub unsafe extern "C" fn markdown_core_snapshot_revision(held: *const Held) -> u64 {
    // SAFETY: `held` is valid for shared read, or null.
    unsafe { held.as_ref() }.map_or(0, |held| held.snapshot.revision().0)
}

/// The document of `held` as a caller-owned `MCB4` document message.
///
/// # Safety
///
/// `held` is a live snapshot pointer or null.
#[no_mangle]
pub unsafe extern "C" fn markdown_core_snapshot_document(held: *const Held) -> *mut u8 {
    // SAFETY: `held` is valid for shared read, or null.
    let Some(held) = (unsafe { held.as_ref() }) else {
        return boxed_wire(wire::failure_wire(wire::CLOSED));
    };
    let document = held.snapshot.materialize_ast();
    boxed_wire(wire::encode(&document).unwrap_or_else(|| wire::failure_wire(wire::BOUNDS)))
}

/// The source of `held` as a caller-owned `MCB4` text message.
///
/// # Safety
///
/// `held` is a live snapshot pointer or null.
#[no_mangle]
pub unsafe extern "C" fn markdown_core_snapshot_text(held: *const Held) -> *mut u8 {
    // SAFETY: `held` is valid for shared read, or null.
    let Some(held) = (unsafe { held.as_ref() }) else {
        return boxed_wire(wire::failure_wire(wire::CLOSED));
    };
    boxed_wire(wire::encode_text(&held.snapshot.text()))
}

/// How many tiles `held` has, or `0` for null.
///
/// # Safety
///
/// `held` is a live snapshot pointer or null.
#[no_mangle]
pub unsafe extern "C" fn markdown_core_snapshot_tile_count(held: *const Held) -> u32 {
    // SAFETY: `held` is valid for shared read, or null.
    unsafe { held.as_ref() }.map_or(0, |held| narrow(Some(held.snapshot.tile_count())))
}

/// A tile index as a `u32`, `u32::MAX` for none.
fn narrow(tile: Option<usize>) -> u32 {
    tile.and_then(|tile| u32::try_from(tile).ok())
        .unwrap_or(u32::MAX)
}

/// The index of the tile that holds `offset`, counted in the session's
/// unit: the last tile for the end of the document, and `u32::MAX` past
/// it, inside a character, in a document with no bytes, or for null.
///
/// # Safety
///
/// `held` is a live snapshot pointer or null.
#[no_mangle]
pub unsafe extern "C" fn markdown_core_snapshot_tile_at(held: *const Held, offset: u32) -> u32 {
    // SAFETY: `held` is valid for shared read, or null.
    let Some(held) = (unsafe { held.as_ref() }) else {
        return u32::MAX;
    };
    let text = held.snapshot.source_text();
    narrow(
        text.to_byte(offset as usize, held.unit)
            .ok()
            .and_then(|byte| held.snapshot.tile_at_byte(byte)),
    )
}

/// The index of the tile of `owner`, as a diff names it, or `u32::MAX`
/// when `held` has none or is null.
///
/// # Safety
///
/// `held` is a live snapshot pointer or null.
#[no_mangle]
pub unsafe extern "C" fn markdown_core_snapshot_tile_of(held: *const Held, owner: u64) -> u32 {
    // SAFETY: `held` is valid for shared read, or null.
    unsafe { held.as_ref() }.map_or(u32::MAX, |held| {
        narrow(held.snapshot.tile_index_of(OwnerId(owner)))
    })
}

/// The part of tile `tile` of `held` that is read for the offsets `start`
/// to `end`, counted in the session's unit, as bytes: none where there is
/// no such tile, the offsets are inside a character, or are not in the
/// tile.
fn part(held: &Held, start: u32, end: u32) -> Option<Bounds> {
    let text = held.snapshot.source_text();
    let start = text.to_byte(start as usize, held.unit).ok()?;
    let end = text.to_byte(end as usize, held.unit).ok()?;
    (start <= end).then(|| Bounds::new(start, end))
}

/// The tokens of tile `tile` of `held` as a caller-owned `MCB4` tile token
/// message (status 4), or a failure message where there is no such tile.
///
/// # Safety
///
/// `held` is a live snapshot pointer or null.
#[no_mangle]
pub unsafe extern "C" fn markdown_core_snapshot_tile_tokens(
    held: *const Held,
    tile: u32,
) -> *mut u8 {
    // SAFETY: `held` is valid for shared read, or null.
    let Some(held) = (unsafe { held.as_ref() }) else {
        return boxed_wire(wire::failure_wire(wire::CLOSED));
    };
    boxed_wire(tokens_wire(
        held,
        tile,
        held.snapshot.tile_bounds_at(tile as usize),
    ))
}

/// The tokens of the part of tile `tile` of `held` that is read for the
/// offsets `start` to `end`, counted in the session's unit, as a
/// caller-owned `MCB4` tile token message (status 4) that tells the bounds
/// of that part, or a failure message where there is no such tile or the
/// offsets are not in it.
///
/// # Safety
///
/// `held` is a live snapshot pointer or null.
#[no_mangle]
pub unsafe extern "C" fn markdown_core_snapshot_tile_tokens_in(
    held: *const Held,
    tile: u32,
    start: u32,
    end: u32,
) -> *mut u8 {
    // SAFETY: `held` is valid for shared read, or null.
    let Some(held) = (unsafe { held.as_ref() }) else {
        return boxed_wire(wire::failure_wire(wire::CLOSED));
    };
    boxed_wire(tokens_wire(held, tile, part(held, start, end)))
}

fn tokens_wire(held: &Held, tile: u32, bounds: Option<Bounds>) -> Vec<u8> {
    let snapshot = &held.snapshot;
    let read = bounds.and_then(|bounds| {
        let part = snapshot.tile_nodes_in(tile as usize, bounds)?.bounds;
        Some((part, snapshot.tile_tokens_in(tile as usize, bounds)?))
    });
    match read {
        Some((part, tokens)) => {
            wire::encode_tile_tokens(part, &tokens, snapshot.source_text(), held.unit)
        }
        None => wire::failure_wire(wire::BOUNDS),
    }
}

/// What tile `tile` of `held` adds to the document, as a caller-owned
/// `MCB4` tile node message (status 5), or a failure message where there
/// is no such tile.
///
/// # Safety
///
/// `held` is a live snapshot pointer or null.
#[no_mangle]
pub unsafe extern "C" fn markdown_core_snapshot_tile_nodes(
    held: *const Held,
    tile: u32,
) -> *mut u8 {
    // SAFETY: `held` is valid for shared read, or null.
    let Some(held) = (unsafe { held.as_ref() }) else {
        return boxed_wire(wire::failure_wire(wire::CLOSED));
    };
    boxed_wire(nodes_wire(
        held,
        tile,
        held.snapshot.tile_bounds_at(tile as usize),
    ))
}

/// What the part of tile `tile` of `held` that is read for the offsets
/// `start` to `end`, counted in the session's unit, adds to the document,
/// as a caller-owned `MCB4` tile node message (status 5) that tells the
/// bounds of that part, or a failure message where there is no such tile
/// or the offsets are not in it.
///
/// # Safety
///
/// `held` is a live snapshot pointer or null.
#[no_mangle]
pub unsafe extern "C" fn markdown_core_snapshot_tile_nodes_in(
    held: *const Held,
    tile: u32,
    start: u32,
    end: u32,
) -> *mut u8 {
    // SAFETY: `held` is valid for shared read, or null.
    let Some(held) = (unsafe { held.as_ref() }) else {
        return boxed_wire(wire::failure_wire(wire::CLOSED));
    };
    boxed_wire(nodes_wire(held, tile, part(held, start, end)))
}

fn nodes_wire(held: &Held, tile: u32, bounds: Option<Bounds>) -> Vec<u8> {
    let snapshot = &held.snapshot;
    match bounds.and_then(|bounds| snapshot.tile_nodes_in(tile as usize, bounds)) {
        Some(nodes) => wire::encode_tile_nodes(nodes, snapshot.source_text(), held.unit),
        None => wire::failure_wire(wire::BOUNDS),
    }
}

/// The delimiter that token `token` of tile `tile` pairs with: its tile in
/// the upper 32 bits and its index among that tile's tokens in the lower,
/// or `u64::MAX` when it pairs with none or `held` is null.
///
/// # Safety
///
/// `held` is a live snapshot pointer or null.
#[no_mangle]
pub unsafe extern "C" fn markdown_core_snapshot_partner_of(
    held: *const Held,
    tile: u32,
    token: u32,
) -> u64 {
    // SAFETY: `held` is valid for shared read, or null.
    unsafe { held.as_ref() }
        .and_then(|held| held.snapshot.partner_of(tile as usize, token))
        .and_then(|(tile, token)| {
            Some((u64::from(u32::try_from(tile).ok()?) << 32) | u64::from(token))
        })
        .unwrap_or(u64::MAX)
}

/// The whole of the container at index `depth` of the path of tile `tile`,
/// in the session's unit: its start in the upper 32 bits and its end in
/// the lower, or `u64::MAX` when there is none or `held` is null.
///
/// # Safety
///
/// `held` is a live snapshot pointer or null.
#[no_mangle]
pub unsafe extern "C" fn markdown_core_snapshot_container_bounds(
    held: *const Held,
    tile: u32,
    depth: u16,
) -> u64 {
    // SAFETY: `held` is valid for shared read, or null.
    unsafe { held.as_ref() }
        .and_then(|held| {
            let bounds = held.snapshot.container_bounds(tile as usize, depth)?;
            let bounds = held
                .snapshot
                .source_text()
                .bounds_in(bounds, held.unit)
                .ok()?;
            let start = u32::try_from(bounds.start).ok()?;
            let end = u32::try_from(bounds.end).ok()?;
            Some((u64::from(start) << 32) | u64::from(end))
        })
        .unwrap_or(u64::MAX)
}

/// The offset in the session's unit of byte `offset` of the snapshot's
/// UTF-8 text, which is where the span of a node starts or ends, or
/// `u32::MAX` when `offset` is past the text or inside a character, or
/// `held` is null.
///
/// # Safety
///
/// `held` is a live snapshot pointer or null.
#[no_mangle]
pub unsafe extern "C" fn markdown_core_snapshot_unit_at(held: *const Held, offset: u32) -> u32 {
    // SAFETY: `held` is valid for shared read, or null.
    unsafe { held.as_ref() }
        .and_then(|held| {
            let at = held
                .snapshot
                .source_text()
                .to_unit(offset as usize, held.unit)
                .ok()?;
            u32::try_from(at).ok()
        })
        .unwrap_or(u32::MAX)
}

/// Zero-based table column index of the cell containing `offset` (counted in
/// the session's unit) inside `tile`, or `u32::MAX` when `offset` is not in a
/// table cell of `tile`, is out of bounds, or `held` is null.
///
/// # Safety
///
/// `held` is a live snapshot pointer or null.
#[no_mangle]
pub unsafe extern "C" fn markdown_core_snapshot_cell_column_at(
    held: *const Held,
    tile: u32,
    offset: u32,
) -> u32 {
    // SAFETY: `held` is valid for shared read, or null.
    unsafe { held.as_ref() }
        .and_then(|held| {
            let at = held
                .snapshot
                .source_text()
                .to_byte(offset as usize, held.unit)
                .ok()?;
            held.snapshot.cell_column_at(tile as usize, at)
        })
        .unwrap_or(u32::MAX)
}

/// Full column alignment vector of the enclosing table when `tile` belongs to
/// a table, encoded as a caller-owned `MCB4` message (status 6), or a failure
/// message (status 1) when `tile` is out of bounds or `held` is null.
///
/// # Safety
///
/// `held` is a live snapshot pointer or null.
#[no_mangle]
pub unsafe extern "C" fn markdown_core_snapshot_table_columns(
    held: *const Held,
    tile: u32,
) -> *mut u8 {
    // SAFETY: `held` is valid for shared read, or null.
    let Some(held) = (unsafe { held.as_ref() }) else {
        return boxed_wire(wire::failure_wire(wire::CLOSED));
    };
    let snapshot = &held.snapshot;
    if snapshot.tile_bounds_at(tile as usize).is_none() {
        return boxed_wire(wire::failure_wire(wire::BOUNDS));
    }
    let cols = snapshot.table_columns(tile as usize);
    boxed_wire(wire::encode_table_columns(
        cols.as_deref().map(|slice| (0, slice)),
    ))
}

/// Starting zero-based column index and column alignment slice for the part of
/// `tile` read for `start` to `end` (in the session's unit), encoded as a
/// caller-owned `MCB4` message (status 6), or a failure message (status 1)
/// when `tile` or `start..end` is out of bounds or `held` is null.
///
/// # Safety
///
/// `held` is a live snapshot pointer or null.
#[no_mangle]
pub unsafe extern "C" fn markdown_core_snapshot_part_table_columns(
    held: *const Held,
    tile: u32,
    start: u32,
    end: u32,
) -> *mut u8 {
    // SAFETY: `held` is valid for shared read, or null.
    let Some(held) = (unsafe { held.as_ref() }) else {
        return boxed_wire(wire::failure_wire(wire::CLOSED));
    };
    let snapshot = &held.snapshot;
    let Some(bounds) =
        part(held, start, end).filter(|&b| snapshot.tile_part_bounds(tile as usize, b).is_some())
    else {
        return boxed_wire(wire::failure_wire(wire::BOUNDS));
    };
    let found = snapshot.part_table_columns(tile as usize, bounds);
    boxed_wire(wire::encode_table_columns(
        found
            .as_ref()
            .map(|(start_col, cols)| (*start_col, cols.as_slice())),
    ))
}
