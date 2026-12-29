#ifndef MARKDOWN_CORE_WIRE_H
#define MARKDOWN_CORE_WIRE_H

#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

typedef struct markdown_core_session markdown_core_session;
typedef struct markdown_core_snapshot markdown_core_snapshot;

/* The C ABI of the parser and incremental session (src/ffi.rs). Every
 * wire-returning function produces one caller-owned MCB4 message
 * (docs/architecture/wire-format.md) released with markdown_core_wire_free.
 *
 * Parses the `size` bytes at `source`, UTF-8, and returns one caller-owned
 * message: a document, or a failure message carrying its status. */
uint8_t *markdown_core_wire_parse(const uint8_t *source, size_t size);

/* Releases a message any function here returned, or nothing for NULL. */
void markdown_core_wire_free(uint8_t *message);

/* An area of `size` zeroed bytes in the parser's heap, aligned to 8, for a
 * host with no allocator of its own there (WebAssembly) to write a source, an
 * edit buffer or feature codes into, or to be given a session in. Null when
 * there is no room. */
uint8_t *markdown_core_alloc(size_t size);

/* Releases an area markdown_core_alloc(size) returned, or nothing for null. */
void markdown_core_release(uint8_t *area, size_t size);

/* Opens an incremental editing session over `size` UTF-8 bytes at `source`
 * with edit coordinate `unit` (0 = UTF-8 bytes, 1 = UTF-16 code units).
 * Returns NULL when `size` exceeds u32 capacity or `unit` is invalid. */
markdown_core_session *markdown_core_session_open(const uint8_t *source, size_t size, uint8_t unit);

/* Closes and frees a session markdown_core_session_open returned, or NULL. */
void markdown_core_session_close(markdown_core_session *session);

/* Returns the current committed revision of `session` (from 1), or 0 for NULL. */
uint64_t markdown_core_session_revision(const markdown_core_session *session);

/* Validates and applies the encoded edit batch (`size` bytes at `edits`)
 * against `base_revision`, returning one MCB4 diff (status 2) or failure
 * (status 1) message released with markdown_core_wire_free. */
uint8_t *markdown_core_session_edit(markdown_core_session *session, uint64_t base_revision, const uint8_t *edits, size_t size);

/* Materializes the current revision of `session` into one MCB4 document
 * message (status 0) released with markdown_core_wire_free. */
uint8_t *markdown_core_session_document(const markdown_core_session *session);

/* Exports the current UTF-8 text of `session` into one MCB4 text message
 * (status 3) released with markdown_core_wire_free. */
uint8_t *markdown_core_session_text(const markdown_core_session *session);

/* Opens a session as markdown_core_session_open does, with a chosen profile:
 * `base` (0 = Markdown Core, 1 = CommonMark), plus the `enable_size` feature
 * codes at `enable`, minus the `disable_size` feature codes at `disable`
 * (docs/specs/features.json). Writes the session to `out_session` and returns
 * NULL, or writes NULL there and returns one MCB4 failure message (status 1)
 * that names the refusal. */
uint8_t *markdown_core_session_open_with_profile(const uint8_t *source, size_t size, uint8_t unit, uint8_t base, const uint16_t *enable, size_t enable_size, const uint16_t *disable, size_t disable_size, markdown_core_session **out_session);

/* Reads the whole document of `session` under another profile, named as
 * markdown_core_session_open_with_profile names one, against `base_revision`.
 * Returns one MCB4 diff (status 2) or failure (status 1) message. */
uint8_t *markdown_core_session_set_profile(markdown_core_session *session, uint64_t base_revision, uint8_t base, const uint16_t *enable, size_t enable_size, const uint16_t *disable, size_t disable_size);

/* Holds the current revision of `session`, in O(1). The snapshot stays as it
 * is while the session is edited, may be read from any thread without a lock
 * on the session, and is released on any thread with
 * markdown_core_snapshot_close. NULL for NULL. */
markdown_core_snapshot *markdown_core_session_snapshot(const markdown_core_session *session);

/* Releases a snapshot markdown_core_session_snapshot returned, or NULL. */
void markdown_core_snapshot_close(markdown_core_snapshot *snapshot);

/* Returns the revision `snapshot` is of, or 0 for NULL. */
uint64_t markdown_core_snapshot_revision(const markdown_core_snapshot *snapshot);

/* Materializes `snapshot` into one MCB4 document message (status 0). */
uint8_t *markdown_core_snapshot_document(const markdown_core_snapshot *snapshot);

/* Exports the UTF-8 text of `snapshot` into one MCB4 text message (status 3). */
uint8_t *markdown_core_snapshot_text(const markdown_core_snapshot *snapshot);

/* Returns how many tiles `snapshot` has, or 0 for NULL. */
uint32_t markdown_core_snapshot_tile_count(const markdown_core_snapshot *snapshot);

/* Returns the index of the tile that holds `offset`, counted in the session's
 * unit (the last tile for the end of the document), or UINT32_MAX past the
 * end, inside a character, in an empty document, or for NULL. */
uint32_t markdown_core_snapshot_tile_at(const markdown_core_snapshot *snapshot, uint32_t offset);

/* Returns the index of the tile of `owner`, as a diff names it, or UINT32_MAX
 * when `snapshot` has none or is NULL. */
uint32_t markdown_core_snapshot_tile_of(const markdown_core_snapshot *snapshot, uint64_t owner);

/* Returns the tokens of tile `tile` as one MCB4 tile token message (status 4),
 * or a failure message (status 1) where there is no such tile. */
uint8_t *markdown_core_snapshot_tile_tokens(const markdown_core_snapshot *snapshot, uint32_t tile);

/* Returns what tile `tile` adds to the document as one MCB4 tile node message
 * (status 5), or a failure message (status 1) where there is no such tile. */
uint8_t *markdown_core_snapshot_tile_nodes(const markdown_core_snapshot *snapshot, uint32_t tile);

/* Returns the tokens of the part of tile `tile` that is read for the offsets
 * `start` to `end`, in the session's unit, as one MCB4 tile token message
 * (status 4) whose bounds are those of that part, or a failure message
 * (status 1) where there is no such tile or the offsets are not in it. */
uint8_t *markdown_core_snapshot_tile_tokens_in(const markdown_core_snapshot *snapshot, uint32_t tile,
                                               uint32_t start, uint32_t end);

/* Returns what the part of tile `tile` that is read for the offsets `start` to
 * `end`, in the session's unit, adds to the document, as one MCB4 tile node
 * message (status 5) whose bounds are those of that part, or a failure message
 * (status 1) where there is no such tile or the offsets are not in it. */
uint8_t *markdown_core_snapshot_tile_nodes_in(const markdown_core_snapshot *snapshot, uint32_t tile,
                                              uint32_t start, uint32_t end);

/* Returns the delimiter that token `token` of tile `tile` pairs with: its tile
 * in the upper 32 bits and its token index in the lower, or UINT64_MAX when it
 * pairs with none or `snapshot` is NULL. */
uint64_t markdown_core_snapshot_partner_of(const markdown_core_snapshot *snapshot, uint32_t tile, uint32_t token);

/* Returns the whole of the container at index `depth` of the path of tile
 * `tile`, in the session's unit: its start in the upper 32 bits and its end
 * in the lower, or UINT64_MAX when there is none or `snapshot` is NULL. */
uint64_t markdown_core_snapshot_container_bounds(const markdown_core_snapshot *snapshot, uint32_t tile, uint16_t depth);

/* Returns the offset in the session's unit of byte `offset` of the snapshot's
 * UTF-8 text, which is where the span of a node starts or ends, or UINT32_MAX
 * when `offset` is past the text or inside a character, or `snapshot` is
 * NULL. */
uint32_t markdown_core_snapshot_unit_at(const markdown_core_snapshot *snapshot, uint32_t offset);

/* Returns the zero-based table column index of the cell containing `offset`
 * (counted in the session's unit) inside `tile`, or UINT32_MAX when `offset`
 * is not in a table cell of `tile`, is out of bounds, or `snapshot` is NULL. */
uint32_t markdown_core_snapshot_cell_column_at(const markdown_core_snapshot *snapshot, uint32_t tile, uint32_t offset);

/* Returns the full logical column alignment vector of the enclosing table when
 * `tile` belongs to a table as one MCB4 table column message (status 6), or a
 * failure message (status 1) where there is no such tile or `snapshot` is
 * NULL. */
uint8_t *markdown_core_snapshot_table_columns(const markdown_core_snapshot *snapshot, uint32_t tile);

/* Returns the starting zero-based column index and column alignment slice for
 * the part of `tile` read for `start` to `end` (in the session's unit) as one
 * MCB4 table column message (status 6), or a failure message (status 1) where
 * there is no such tile, the offsets are not in it, or `snapshot` is NULL. */
uint8_t *markdown_core_snapshot_part_table_columns(const markdown_core_snapshot *snapshot, uint32_t tile,
                                                   uint32_t start, uint32_t end);

#ifdef __cplusplus
}
#endif

#endif
