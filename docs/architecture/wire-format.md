# MCB4: the native AST wire format

Every binding receives a parse as one byte message, **MCB4**, and builds its
immutable value tree from it without calling back into native code: ES
(WebAssembly), Kotlin (JVM, Android and Native) and Swift.

There is one encoder, `packages/markdown-core-rs/src/wire.rs`, behind the C
ABI of `src/ffi.rs`, and one message shape. The message is a projection
of the [canonical AST contract](../specs/canonical-ast.json): record layouts
are not listed here because they *are* the contract's kinds, values and
fields, in the contract's order. Adding a field to a kind changes the wire the
same way it changes every binding's model. **MCB4** is an internal,
co-versioned in-memory contract between `markdown-core-rs` and the bindings
shipped from the same commit and release; messages are never persisted or
exchanged across versions, so wire layout refinements travel atomically with
every binding under the `MCB4` header.

## Ownership and lifetime

```c
typedef struct markdown_core_session markdown_core_session;
typedef struct markdown_core_snapshot markdown_core_snapshot;

uint8_t *markdown_core_wire_parse(const uint8_t *source, size_t size);
void markdown_core_wire_free(uint8_t *message);
uint8_t *markdown_core_alloc(size_t size);
void markdown_core_release(uint8_t *area, size_t size);

markdown_core_session *markdown_core_session_open(const uint8_t *source, size_t size, uint8_t unit);
uint8_t *markdown_core_session_open_with_profile(const uint8_t *source, size_t size, uint8_t unit, uint8_t base, const uint16_t *enable, size_t enable_size, const uint16_t *disable, size_t disable_size, markdown_core_session **out_session);
void markdown_core_session_close(markdown_core_session *session);
uint64_t markdown_core_session_revision(const markdown_core_session *session);
uint8_t *markdown_core_session_edit(markdown_core_session *session, uint64_t base_revision, const uint8_t *edits, size_t size);
uint8_t *markdown_core_session_set_profile(markdown_core_session *session, uint64_t base_revision, uint8_t base, const uint16_t *enable, size_t enable_size, const uint16_t *disable, size_t disable_size);
uint8_t *markdown_core_session_document(const markdown_core_session *session);
uint8_t *markdown_core_session_text(const markdown_core_session *session);

markdown_core_snapshot *markdown_core_session_snapshot(const markdown_core_session *session);
void markdown_core_snapshot_close(markdown_core_snapshot *snapshot);
uint64_t markdown_core_snapshot_revision(const markdown_core_snapshot *snapshot);
uint8_t *markdown_core_snapshot_document(const markdown_core_snapshot *snapshot);
uint8_t *markdown_core_snapshot_text(const markdown_core_snapshot *snapshot);
uint32_t markdown_core_snapshot_tile_count(const markdown_core_snapshot *snapshot);
uint32_t markdown_core_snapshot_tile_at(const markdown_core_snapshot *snapshot, uint32_t offset);
uint32_t markdown_core_snapshot_tile_of(const markdown_core_snapshot *snapshot, uint64_t owner);
uint8_t *markdown_core_snapshot_tile_tokens(const markdown_core_snapshot *snapshot, uint32_t tile);
uint8_t *markdown_core_snapshot_tile_nodes(const markdown_core_snapshot *snapshot, uint32_t tile);
uint8_t *markdown_core_snapshot_tile_tokens_in(const markdown_core_snapshot *snapshot, uint32_t tile,
                                               uint32_t start, uint32_t end);
uint8_t *markdown_core_snapshot_tile_nodes_in(const markdown_core_snapshot *snapshot, uint32_t tile,
                                              uint32_t start, uint32_t end);
uint64_t markdown_core_snapshot_partner_of(const markdown_core_snapshot *snapshot, uint32_t tile, uint32_t token);
uint64_t markdown_core_snapshot_container_bounds(const markdown_core_snapshot *snapshot, uint32_t tile, uint16_t depth);
uint32_t markdown_core_snapshot_unit_at(const markdown_core_snapshot *snapshot, uint32_t offset);
uint32_t markdown_core_snapshot_cell_column_at(const markdown_core_snapshot *snapshot, uint32_t tile, uint32_t offset);
uint8_t *markdown_core_snapshot_table_columns(const markdown_core_snapshot *snapshot, uint32_t tile);
uint8_t *markdown_core_snapshot_part_table_columns(const markdown_core_snapshot *snapshot, uint32_t tile,
                                                   uint32_t start, uint32_t end);
```

`markdown_core_wire_parse` parses `source` and returns one caller-owned
message. A result too large to encode is a failure message. The message
borrows nothing: the document is freed before the call returns. A
WebAssembly host copies sources and encoded edit batches into an area
`markdown_core_alloc` gives it and releases it with the same size.

`markdown_core_session_open` opens a stateful incremental session with edit
coordinate `unit` (`0` = UTF-8 bytes, `1` = UTF-16 code units), released with
`markdown_core_session_close`. `markdown_core_session_edit` reads a batch of
`u32 count` edits (`u64 start`, `u64 end`, `String text`), advances the session
atomically without materializing the AST, and returns a status `2` diff message
(or status `1` failure). `markdown_core_session_document` materializes the
session's current revision as a standard status `0` document message on demand,
and `markdown_core_session_text` exports the current source as a status `3`
message. Every returned message is freed with `markdown_core_wire_free`.

### Profiles

`markdown_core_session_open` reads the Markdown Core dialect.
`markdown_core_session_open_with_profile` reads a chosen one: a `base` (`0`
Markdown Core, `1` CommonMark), plus the features whose codes are at `enable`,
minus those at `disable`. The codes are those of
[`docs/specs/features.json`](../specs/features.json), from which the feature
list of the Rust core and of every binding is written; a code is never reused.
It writes the session to `out_session` and returns null, or writes null there
and returns a failure message. `markdown_core_session_set_profile` names a
profile the same way and reads the whole document again under it, returning a
status `2` diff, in which every tile goes and comes, or a failure.

A choice is refused, never read as another: a feature on both lists, a feature
left on without one it requires (`Spans` requires `Attributes`), and a code
that names no feature or no base each fail with status `1`, failure `7`.

### Snapshots

`markdown_core_session_snapshot` holds the session's current revision in
`O(1)`. The snapshot stays as it is while the session is edited and after the
session is closed, is read from any thread without a lock on the session, and
is released on any thread with `markdown_core_snapshot_close`. Its readers
return the document (status `0`), the text (status `3`), the tokens of one
tile or part (status `4`), the nodes of one tile or part (status `5`) and the
table column slice of one tile or part (status `6`), and answer five
questions without a message: the tile at an offset or of a diff's owner
(`UINT32_MAX` for none), the partner of a token (tile in the upper 32 bits,
token index in the lower; `UINT64_MAX` for none), the whole of a container
of a tile's path (start in the upper 32 bits, end in the lower; `UINT64_MAX`
for none), the zero-based table column index of a tile at an offset
(`UINT32_MAX` outside any table row), and the offset in the session's unit of
a byte of the UTF-8 text (`UINT32_MAX` past the text or inside a character).
Offsets in and out are in the session's unit, but the byte that
`markdown_core_snapshot_unit_at` takes.

## Primitives

All integers are little-endian and unaligned.

| Wire type | Encoding |
| --- | --- |
| `u8`, `u32`, `u64`, `i32`, `i64` | fixed width |
| `Bool` | `u8`, 0 or 1 |
| `Int` | `i64` |
| `String` | `u32` byte length, then that many UTF-8 bytes |
| an enum `E` | `u8` index into `enums.E`, from 0 |

## Message

```
"MCB4"  u32 message length  u8 status  body
```

The message length counts every byte of the message, the header included, so
a reader that received only a pointer knows where the message ends.

- Status 1 is a failure. The body is one `u32` status (`ALLOCATION_FAILED` 1,
  `OUT_OF_BOUNDS` 2, `KIND_MISMATCH` 3, `STALE_REVISION` 4, `INVALID_EDIT` 5,
  `SESSION_CLOSED` 6, `INVALID_PROFILE` 7), and the message ends, except
  after `INVALID_PROFILE`, which is followed by `u8` which refusal (`1` a
  feature without one it requires, `2` a feature both enabled and disabled,
  `3` a code that names no feature, `4` a code that names no base) and two
  `u16`: the feature and the feature it lacks, or the code refused and `0`.
- Status 0 is a document. The body is a sequence of node records in
  **post-order**, ending with the `Document`'s record, followed by the
  document's definition tables.
- Status 2 is a session edit diff: `u64 base_revision`, `u64 new_revision`,
  `[(Bounds, Bounds)]` committed text edits (old range, new range), the changed
  tiles: a `u32` count, then per tile `u64 owner`, `Bool` then the `Bounds` it
  had when the flag is set (unset: the tile was inserted), `Bool` then, when
  the flag is set, the `Bounds` it has followed by a `u32` count and `[Bounds]`
  of the disjoint touched parts of it that do not read as they did (unset: the
  tile was removed), and `u8` causes, a bit set: `1` text, `2` structure, `4`
  reference; followed by the changed container shells: a `u32` count, then per
  container `u64 opener_owner`, `Bounds` of the container in the new text,
  `u16` depth (little-endian), and `u8` altered shell fields (`1` anchor, `2`
  attributes, `4` callout, `8` code_info, `16` closed, `32` tight, `64`
  columns, `128` level). Tiles are ordered by new position, then old. Every
  offset is in the session's unit: one of the text before the edit counts in
  that text, and one of the text after it in the new text.
- Status 3 is a session source text export: one `String`.
- Status 4 is the tokens of one tile: the tile's `Bounds`, a `u32` count, then
  per token its `Bounds`, `u8` class (`0` content, `1` delimiter, `2` prefix,
  `3` space, `4` literal), for a delimiter alone its `u8` role (`0` open, `1`
  close, `2` inner), `u8` state (`0` paired, `1` unclosed, `2` unmatched, `3`
  unresolved) and partner (`u8` `0` none, `1` the token at the `u32` index
  that follows, `2` the other fence of the container at the `u32` index of
  the tile's path that follows, `3` a delimiter of the tile outside the part
  that was read), and its owner: `u8` `0` the node at the
  `u32` pre-order ordinal that follows, `1` the container at the `u32` index
  of the tile's path that follows, `2` the tile. The tokens are in source
  order and partition the tile.
- Status 5 is what one tile, or a part of one, adds to the document: the
  `Bounds` that were read; its path, a `u32` count of heads, outermost first,
  each written as what it tells beside its node: `u32` slot, `Bool` closed
  (the fence that closes the node is there, or no fence closes such a node),
  and `Bool` then the opener's `Bounds` and `u32` head node count when the node
  starts in what was read; `Bool` then the `Bounds` and `String` literal of the
  lines the tile holds of a fenced block; then the body of a status `0`
  message: the records, in post-order, of a `Document` whose span is what was
  read, and its tables. The content of that document is the nodes that were
  read and, after them, the node of each head in the order of the path, as the
  record of that node with no node in it. A node's pre-order ordinal among the
  nodes that were read, which a token's owner names, is its id less 2.
- Status 6 is the table column slice of one tile or a part of one: `Bool`
  present (`0` when the queried tile or part is outside any table), and when
  present `u32` starting zero-based column index followed by `[TableColumn]`
  (`u32` count and that many `u8` `Flow` ordinals).

The span of a node is a range of the UTF-8 text wherever a node is: in a
status `0` message and in a status `5` message alike, so that a node of a
tile is the node the document has there. Every other offset of a status
`2`, `4` or `5` message, the bounds of a tile, of an opener and of a share
among them, is in the session's unit, and
`markdown_core_snapshot_unit_at` gives the end of a span in that unit.

## Values

A value type of the contract encodes structurally from its declaration:

- A value with `fields` writes each field in order.
- A value with `branches` writes a `u8` branch index -- the branch's position
  in the declaration, from 0 -- and then that branch's fields.
- `Bounds`, a node's span, is `u32` start and `u32` end, in bytes of the
  UTF-8 source.

A field of type `T` writes `T`. `T?` writes a `u8` presence, 0 or 1, and `T`
when present. `[T]` writes a `u32` count and that many `T`.

## Node records

A record is:

```
u8 kind ordinal   u64 id   span: Bounds   anchor: String?   attributes: Attributes   fields
```

followed by the kind's fields in the contract's order. Ids number the nodes
from 1 in canonical walk order. A **node-valued**
field -- one whose type names a kind, or `Markup` -- writes counts instead of
nodes:

| Field type | Written |
| --- | --- |
| `K` | nothing; `K?` writes its `u8` presence |
| `[K]`, `[Markup]` | `u32` count; `[Markup]?` writes a presence and, when present, the count |
| `[[Markup]]` | `u32` collection count, then a `u32` count per collection |

The nodes themselves are the records immediately before this one: every
node-valued field's nodes, field after field in canonical walk order (a
`Document`'s metadata before its content), each
field's nodes in stored order, each node's own subtree before it. A reader
keeps a stack of built nodes; a record's counts sum to the number it takes
off the top of that stack, which it hands out to its fields in order before
pushing the node it builds. The message is valid when, at its end, the stack
holds exactly one node and it is the `Document`.

The same holds for a node-valued field inside a value: an inline note's
`Citation` writes its referent's `FootnoteTarget.note` branch index and
nothing for the `Footnote`, which is the first node the record takes, ahead
of its prefix and suffix.

A field typed with a kind accepts only that kind. `[Markup]` accepts content
kinds only: every kind other than `Document` that no field of a kind names as
its type. A field of a value, such as `FootnoteTarget.note`, does not make its
kind a non-content kind, so `Footnote` is content where it is written.

Because children precede parents, a reader never needs recursion or a second
pass, and the encoder never needs to know a subtree's size before writing it.

## Definition tables

After the `Document` record, the message writes the document's footnote
table and its Reference table. Each is a `u32` count and that many `u64`
ids: every `Footnote`, inline notes included, and every `Reference` of the
document, in source order. A reader
resolves each id to the node it built with that id; an id that names no node
of that kind is invalid.

The reference label table follows: a `u32` count and that many entries, each
a label `String` and a `u64` id, one per normalized label a `reference`
destination resolves, in byte order of the label. The id names the
`Reference` the label resolves to, as `Destination` defines it; an id that
names no `Reference` is invalid. A reader answers
a document's reference lookup from this table.

Scopes are not on the wire. A binding computes them from the node's span and
the source.

## What a reader checks

A reader validates the *encoding*: the header, lengths, counts against the
bytes and the stack, kinds against the fields that take them, `Bool` and enum
and branch ranges, definition table ids, reference label ids, and integers that
its own model cannot represent. The semantic invariants of the AST (heading levels, table
widths, list facts) are the parser's to keep and its suites' to test; a reader does
not re-derive them.
