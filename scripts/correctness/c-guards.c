/* The coverage guards of the C parser, for a batch of inputs: the oracle's
 * side of the closure (`closure.mjs`), so that the minimal test set reaches
 * what C reaches as well as what Rust does.
 *
 * Built by `cover.mjs` against the C engine compiled with clang's
 * `-fsanitize-coverage=trace-pc-guard`. Reads inputs as a byte count, a line
 * feed, and that many bytes; for each, parses and dumps it, then writes the
 * guards it reached, space separated, on one line. */
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#include <markdown_core.h>

static uint32_t total;
static uint8_t *seen;

void __sanitizer_cov_trace_pc_guard_init(uint32_t *start, uint32_t *stop) {
    if (start == stop || *start) {
        return;
    }
    for (uint32_t *guard = start; guard < stop; guard++) {
        *guard = ++total;
    }
    uint8_t *wider = realloc(seen, total + 1);
    if (!wider) {
        abort();
    }
    seen = wider;
    memset(seen, 0, total + 1);
}

void __sanitizer_cov_trace_pc_guard(uint32_t *guard) {
    if (seen) {
        seen[*guard] = 1;
    }
}

int main(void) {
    size_t size;
    while (scanf("%zu", &size) == 1 && getchar() == '\n') {
        uint8_t *data = malloc(size ? size : 1);
        if (!data || fread(data, 1, size, stdin) != size) {
            return 1;
        }
        memset(seen, 0, total + 1);
        markdown_core_document *document = NULL;
        if (markdown_core_document_parse(data, size, &document) == MARKDOWN_CORE_OK) {
            uint8_t *dump = NULL;
            size_t length = 0;
            if (markdown_core_document_dump(document, markdown_core_document_root(document), data, size, &dump,
                                            &length) == MARKDOWN_CORE_OK) {
                markdown_core_dump_free(dump);
            }
            markdown_core_document_free(document);
        }
        free(data);
        for (uint32_t guard = 1; guard <= total; guard++) {
            if (seen[guard]) {
                printf("%u ", guard);
            }
        }
        putchar('\n');
    }
    return 0;
}
