# Incremental parsing

[Documentation](../specs/README.md) · [Testing](testing.md) · [Progress record](../plans/2026-11-30-incremental-rewrite-progress.md)

This document is the design record of the editing session of the Rust
parser: a document that takes edits and answers each batch with a new
immutable snapshot that is equal to a fresh parse of the new text, together
with a change set. The one-shot `parse` and the session run the same parse
core; a fresh open is the session's parse with nothing to reuse.

Status and evidence per stage live in the
[progress record](../plans/2026-11-30-incremental-rewrite-progress.md); the
frozen target cases live in [`specs/incremental`](../../specs/incremental).

## 1. Sources read

Fixed on 2026-11-30. The ideas taken are the versioned snapshot, the edit
interpolation and the reuse of old results; no algorithm, dependency or
grammar is imported.

| Source | Revision read | What it is evidence for |
| --- | --- | --- |
| Zed `crates/language/src/syntax_map.rs` | commit `9c31b31d665a3f07972e1c3f0ec4fb2c9765b5ad`, file sha256 `080a4086…5aaf` | `SyntaxSnapshot` is a `SumTree` of layers; `interpolate` maps old layers through anchored edits; `reparse` walks a `ChangeRegionSet` and keeps every layer whose range no changed region intersects |
| Tree-sitter `docs/src/using-parsers/3-advanced-parsing.md` | commit `b5c74b4d907e2b9b8fdc88f914d7abe9144486a1` | edit first (positions), then parse with the old tree; included ranges for languages inside languages |
| tree-sitter-markdown README | commit `41ff24a6c775492c543b09228aeb98d1cd2b3a0f` | split block/inline grammars; explicitly not a correctness oracle ("not recommended where correctness is important"), so it is not one here |
| markdown-rs | tag `1.0.0`, commit `1506572f9b406431402928f3a8b3df0b4ae2d8f5` (the base already imported, `UPSTREAM.md`) | the tokenizer, constructs, resolvers and subtokenizer that this design keeps |
| cmark-gfm | HEAD `7fe8904ee31fa24b772ae565c4908b1394850de6` (ls-remote only) | feature baseline already frozen by `docs/specs/dialect` and the vendored `specs/upstream` texts; no new reading needed |
| Zed Markdown docs pages | not fetched (zed.dev not reachable from the sandbox) | limitation recorded; nothing depends on them |

## 2. Language and decision order

The language is the frozen repository dialect: `docs/specs/dialect/*.md`, the
fixtures under `specs/fixtures` and the upstream texts under `specs/upstream`
(`UPSTREAM.md`, *Language authority*). This rewrite adds no syntax. The
profile machinery (section 6) can turn a feature off for tests and for the
conflict matrix; the default profile is the dialect with every feature on.

Decisions follow: this task's explicit targets, then the dialect pages and
fixtures, then compatible defaults (marked as such in the difference ledger
`specs/incremental/ledger.md`). The four result kinds are kept apart:

- **spec_expected**: `specs/incremental/targets.json`, the dialect fixtures;
  written by hand, never generated.
- **legacy_observed**: the continuous parse of revision `120ddeb`
  (`markdown_core::oracle`, test-only; it shares the construct code, so a
  ledger entry that changes a construct changes it too), the differential baseline.
- **new_full_actual**: `Session::open(text).snapshot()`.
- **incremental_actual**: the snapshot after `Session::edit`.

## 3. Components and ownership

| Component | Where | Owns (sole writer) | Operations |
| --- | --- | --- | --- |
| `Session` / transaction | `session/mod.rs` | the current `Snapshot`; the only publisher | `open`, `snapshot`, `edit`, `reprofile`; a refused batch publishes nothing |
| `Text` | `session/text.rs` over `session/tree.rs` | persistent chunk tree (1 KiB chunks) with byte, line and UTF-16 measures | O(log n) offset, line and UTF-16 lookup, slice, edit; unchanged chunks shared |
| `Profile` | `profile.rs`, `choice.rs` | the features that are off | `Profile::dialect()`, `without(feature)`; the choice driver skips the entries of a feature that is off |
| Block phase | `session/phase.rs`, `parser.rs`, `construct/document.rs` | per piece: block events, length, reach, labels defined | parse a piece from a clean boundary to the next one, in a window |
| Inline phase | `session/inline.rs` | per host: key, events per chunk, questions asked | parse the hosts of a piece; take a host from the memo when its key and answers hold |
| Dependency index | `session/index.rs` (persistent maps, order keys), `session/mod.rs` | label → keys of defining pieces; (kind, label) → keys of asking pieces | withdraw and add contributions; membership flips and winner changes |
| Projection | `session/mod.rs` | each piece's nodes (spans relative to it), `Delta`, `Work` | `blocks`, `node_at`, `host_parts`, `resolve`, `document()` on request |

A piece (the code's name for a segment) is the unit of block replay, sharing
and ownership. A snapshot is a persistent tree of pieces, each holding its
body in an `Arc`, so an old snapshot keeps its text, events, nodes and index
after later edits, and a new revision copies O(log n) tree nodes
(`tests/incremental_work.rs` measures it).

## 4. Segments and the clean boundary

The parser is markdown-rs's state machine: a document tokenizer feeds each
line to a flow tokenizer under the open containers; resolvers rewrite the
events; content and text are tokenized later from linked chunks. Its state
between lines is not a value that can be compared, so the checkpoint is not a
saved state but a **state proven equal to the initial one**:

> A *clean boundary* is a line start `t` where, after the line before it is
> fed, no container is open, the flow tokenizer is back at its start with no
> attempt, no open token, no pending definition term and nothing a lazy line
> could continue; the line before `t` is blank; the line at `t` is not blank;
> and no rule of the profile that looks back across blank lines starts at
> `t` (definition-list markers, block-identifier lines and the like; the
> profile lists them).

At such a line the tokenizer's state equals the state of a fresh document
tokenizer that starts at `t`, except for the document start itself
(properties are only read at byte 0). So the parse is defined as a sequence
of **segments**: a fresh tokenizer starts at byte 0, runs until it reaches a
clean boundary, is flushed there and resolved, and the next segment starts at
that boundary with a fresh tokenizer. A fresh open does exactly this; nothing
else. Equality with the old continuous parse is therefore a property that the
differential suite proves (section 9), and new-full ↔ incremental equality is
structural: both produce the same sequence of segments.

Each segment records the bytes it **read**, `[lo, hi)`: from the line ending
before its start (one byte of look-behind, which constructs that check the
previous character see as they would in the whole text) to one past the last
byte any step examined, the end of the input counting as a byte. Every byte
the tokenizer is fed is recorded (`ParseState::read`, from
`tokenizer::byte_action`), which covers the `ahead` scratch tokenizers and
the boundary checks; the block constructs that look at raw bytes past the
cursor (`definition_term::near` and its line end, `heading_atx`,
`heading_setext::shaped`, `raw_flow::ticked`, `table::celless`,
`block_identifier::end`) record the furthest byte they examine
([inventory](incremental-inventory.md)). A segment's result is a function of
those bytes:

```
segment(text) = f(text[lo..hi])           (given a fresh start at its first byte)
```

## 5. The transaction

`Session::edit(base, edits)` runs, in this order, on private state; the new
snapshot is published at the end, or nothing is.

1. **Validate and map.** `base` must be the current revision; every range
   must be in bounds and on character starts; sorted, two edits may not
   overlap or meet at a point where one is an insertion. Replacements that
   change nothing are dropped; a batch left empty returns the current
   snapshot with an empty delta and zero work (E09).
2. **Replay.** A piece is *touched* when an edit changes a byte of its read
   range `[start - 1, start + reach)`. The tree's measure keeps the furthest
   reach of every subtree, so the first touched piece is found in O(log n).
   From its start, pieces are parsed in the new text, each in a window of the
   rope (1 KiB past its start to a line end, doubled while the piece reads to
   the window's end). After each new piece ending at `t'`, if `t'` lies
   outside inserted text and its old position `t` starts an old piece that no
   edit touches, the run splices: the old pieces from there on are kept.
   Later edits start their own run, so scattered edits stay local. A new
   piece whose bytes and block events equal those of the old piece at the
   same place takes that piece's body (its own reach is kept on the piece:
   bodies are shared, look-ahead is not).
3. **Definitions.** The block phase reports each piece's link and footnote
   labels. The replaced pieces' contributions are withdrawn and the new ones
   added, under fresh order keys between the neighbours'.
4. **Inline.** Each new piece parses its hosts with the new answers; a host
   whose key (bytes from its first line start to its last line end, chunk
   positions relative to its first chunk, columns) matches a host of a
   replaced piece, whose following bytes equal those that host's parse
   examined past its lines (only `label_end::label_follows` reads there, at
   most one label, recorded), and whose recorded answers still hold, takes
   that result moved to its place. Keys hold each host's own lines, one
   shared copy for all hosts on the same lines (the cells of a row), so all
   keys together are about the text's size.
5. **Remote owners.** For every label whose membership flipped, the retained
   pieces that asked it are inlined again (their own hosts as the memo, so
   only hosts whose answers changed are parsed). For every link label whose
   winning definition changed (destination or title), the retained pieces
   that asked it are reported. Both are `Delta::semantic` entries.
6. **Commit.** The pieces are spliced right to left; the block deltas leave
   out reused ends; the revision advances by one.

`Work` counts what ran: full parses and their reasons, block lines parsed
(window retries included), inline hosts parsed and their ranges.

## 6. The profile

A feature is a set of entries in the choice lists of flow, text and string
(`choice.rs`). `choice::feature(step)` names the feature of an entry, and the
driver skips the entries of a feature the parse's profile has off, so the
bytes they would start fall to the next entries and to data: the base
grammar, with no other change. Only cross links are a feature today
(`Feature::CrossLinks`, P01). `Session::reprofile` parses the text again
with the new profile, a full parse counted with the reason `ProfileChanged`.

Not built, against the plan of stage 0: a `RuleId` per entry with families,
a validated registration step and `StateName::Rule` for rules registered from
outside. The gating above is the whole profile mechanism
([progress record](../plans/2026-11-30-incremental-rewrite-progress.md)).

## 7. Positions

Internal coordinates are UTF-8 byte offsets, half-open. Lines end at LF, CR
or CRLF, and a chunk of the rope never splits a character or a CRLF. Nodes
inside a piece store spans relative to the piece start; `Snapshot::blocks`
and `node_at` add the piece's start, which the tree yields in O(log n).
`document()` builds the canonical AST with absolute spans in O(n), once per
snapshot, on request. UTF-16 offsets convert through the rope's measure in
O(log n) (`Text::utf16_of`, `offset_of_utf16`).

## 8. API and errors

```rust
use markdown_core::session::{Edit, Profile, Session};
let mut session = Session::open(text, &Profile::dialect());
let snapshot = session.snapshot();               // cheap, immutable, Send + Sync
let applied = session.edit(snapshot.revision(), &[Edit::new(3..6, "猫咪")])?;
applied.snapshot; applied.delta; applied.work;
```

`EditError` is `StaleRevision`, `OutOfBounds`, `InsideChar` (code
`NotCharBoundary`) or `Overlap`, each naming the offending edit. A refused
batch leaves the session, its revision and every snapshot as they were.

`markdown_core::parse` and `wire::parse` (and through it the C ABI the
Swift, Kotlin and ES bindings call) run the segmented parse of a session's
open with nothing kept for later edits (`session::parse`). The continuous
parse is `markdown_core::oracle::parse`, which only tests and examples call.
The names follow the crate's rule that identifiers hold no `g`, `j` or `y`
(`tests/names.rs`): `edit`, `reprofile`, `host_parts`, `Delta`, pieces.

## 9. Evidence

| Gate | Test or tool |
| --- | --- |
| Target cases E01–E09, P01 | `tests/incremental_cases.rs` over `specs/incremental/targets.json` |
| Three-way equality on the fixtures | `tests/incremental_equivalence.rs`: oracle ↔ `parse` ↔ open on 4199 examples; open ↔ incremental after 35 441 scripted edits |
| Random histories | `tests/incremental_random.rs`: 20 seeds × 100 steps; `--ignored` 100 × 500 (`HISTORY_SEEDS=a..b` for others), each step checked against a fresh open and the oracle |
| Random differential of the one-shot parse | `examples/differential.rs` |
| Work gates (D) | `tests/incremental_work.rs`: 1k, 10k, 100k paragraphs |
| Timing (E) | `examples/bench.rs` |
| Fault injection (G) | `tests/incremental_faults.rs` |
| Reproduce one edit | `examples/rerun.rs` |
