#ifndef MARKDOWN_CORE_WIRE_H
#define MARKDOWN_CORE_WIRE_H

#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

typedef struct markdown_core_session markdown_core_session;

/* The C ABI of the parser and incremental session (src/ffi.rs). Every
 * wire-returning function produces one caller-owned MCB4 message
 * (docs/architecture/wire-format.md) released with markdown_core_wire_free.
 *
 * Parses the `size` bytes at `source`, UTF-8, and returns one caller-owned
 * message: a document, or a failure message carrying its status. */
uint8_t *markdown_core_wire_parse(const uint8_t *source, size_t size);

/* Releases a message returned by markdown_core_wire_parse,
 * markdown_core_session_edit, markdown_core_session_document, or
 * markdown_core_session_text, or nothing for NULL. */
void markdown_core_wire_free(uint8_t *message);

/* An area of `size` bytes in the parser's heap, for a host with no allocator
 * of its own there (WebAssembly) to write a source or edit buffer into. */
uint8_t *markdown_core_alloc(size_t size);

/* Releases an area markdown_core_alloc(size) returned. */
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

#ifdef __cplusplus
}
#endif

#endif
