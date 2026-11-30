#ifndef MARKDOWN_CORE_WIRE_H
#define MARKDOWN_CORE_WIRE_H

#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

/* The C ABI of the parser (src/ffi.rs). A parse is one MCB4 message, the byte
 * message every binding builds its value tree from; the format is specified
 * in docs/architecture/wire-format.md.
 *
 * Parses the `size` bytes at `source`, UTF-8, and returns one caller-owned
 * message: a document, or a failure message carrying its status. The message
 * borrows nothing; release it with markdown_core_wire_free. */
uint8_t *markdown_core_wire_parse(const uint8_t *source, size_t size);

/* Releases a message markdown_core_wire_parse returned, or nothing for NULL. */
void markdown_core_wire_free(uint8_t *message);

/* An area of `size` bytes in the parser's heap, for a host with no allocator
 * of its own there (WebAssembly) to write a source into. */
uint8_t *markdown_core_alloc(size_t size);

/* Releases an area markdown_core_alloc(size) returned. */
void markdown_core_release(uint8_t *area, size_t size);

#ifdef __cplusplus
}
#endif

#endif
