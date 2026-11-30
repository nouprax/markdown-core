# MCB4: the native AST wire format

Every binding receives a parse as one byte message, **MCB4**, and builds its
immutable value tree from it without calling back into native code: ES
(WebAssembly), Kotlin (JVM, Android and Native) and Swift.

There is one encoder, `packages/markdown-core-rs/src/wire.rs`, behind the C
ABI of `src/ffi.rs`, and one message shape. The message is a projection
of the [canonical AST contract](../specs/canonical-ast.json): record layouts
are not listed here because they *are* the contract's kinds, values and
fields, in the contract's order. Adding a field to a kind changes the wire the
same way it changes every binding's model.

## Ownership and lifetime

```c
uint8_t *markdown_core_wire_parse(const uint8_t *source, size_t size);
void markdown_core_wire_free(uint8_t *message);
uint8_t *markdown_core_alloc(size_t size);
void markdown_core_release(uint8_t *area, size_t size);
```

`markdown_core_wire_parse` parses `source` and returns one caller-owned
message. A result too large to encode is a failure message. The message
borrows nothing: the document is freed before the call returns. A
WebAssembly host copies the source into an area `markdown_core_alloc` gives
it and releases it with the same size.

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

- Status 1 is a failure. The body is one `u32` status (`ALLOCATION_FAILED`
  1, `OUT_OF_BOUNDS` 2, `KIND_MISMATCH` 3), and the message ends. A parse
  fails only with `OUT_OF_BOUNDS`, for a document too large for the message
  length.
- Status 0 is a document. The body is a sequence of node records in
  **post-order**, ending with the `Document`'s record, followed by the
  document's definition tables.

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
