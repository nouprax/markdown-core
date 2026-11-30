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
  (`markdown_core::legacy`, test-only), the differential baseline.
- **new_full_actual**: `Session::open(text).snapshot()`.
- **incremental_actual**: the snapshot after `apply_edits`.

## 3. Components and ownership

| Component | Where | Owns (sole writer) | Operations |
| --- | --- | --- | --- |
| `Session` / transaction | `session/mod.rs` | current `Snapshot`; the only publisher | `open`, `snapshot`, `apply_edits`, `reconfigure`; a failed batch publishes nothing |
| `Text` (TextStore/PositionMap) | `session/text.rs` over `session/tree.rs` | persistent chunk tree with byte, line and UTF-16 summaries | O(log n) offset/line/UTF-16 lookup, slice, edit; unchanged chunks shared |
| `Profile` (GrammarProfile) | `session/profile.rs` | compiled rule table, feature set, identity | built and validated once, read-only in a revision |
| Driver (ParseDriver) | `session/driver.rs` | the private transaction: dirty intervals, replay queue, inline queue, counters | choose restart, replay, splice, schedule inline and semantic work, commit |
| Block layer | `session/segment.rs`, `parser.rs` | the persistent sequence of segments: block events, read ranges, hosts | parse a segment from a clean boundary, cut at the next one |
| Inline layer | `session/segment.rs` (`inline`) | per host: chunks, events, definition queries | parse the hosts of a segment, reuse identical hosts |
| Dependency index | `session/index.rs` | label → defining segments; label → segments that asked | withdraw/add contributions, report labels whose answer changed |
| Projection / change set | `session/mod.rs` | the AST of each segment (relative spans), `ChangeSet`, `Work` | blocks, node lookup, explicit `document()` materialization |

A segment is the unit of block replay, sharing and ownership. Each segment
holds `Arc` bodies; a snapshot is a persistent tree of segments, so an old
snapshot keeps its text, events, nodes and index after later edits.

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
byte any step examined, the end of the input counting as a byte. Reads go
through one accessor (`parser::Source`), so lookahead (the `ahead` scratch
tokenizers, fence and comment scans, the boundary checks themselves) is
recorded by construction. A segment's result is a function of those bytes:

```
segment(text) = f(text[lo..hi])           (given a fresh start at its first byte)
```

## 5. The transaction

`apply_edits(base, edits)` runs, in this order, on private state:

1. **Validate and map.** `base` must be the current revision. Every range is
   in the base text, on character boundaries; replacements may not overlap;
   two insertions at one point, or an insertion on the boundary or inside of a
   replacement of the same batch, are refused (merge them into one
   replacement). The batch may be in any order. An empty batch, or one whose
   every replacement equals the old bytes, returns the same revision, an
   empty change set and zero work. Otherwise the text tree is edited (O(k log
   n)), and an edit map old ↔ new is built (left affinity at a replacement's
   start, right at its end).
2. **Find the restart.** A segment is *touched* when an edit changes the
   bytes it read: a replacement `[a, b)` with `a < hi && b > lo`, an insertion
   at `a` with `lo < a < hi`. The tree keeps, per subtree, the furthest read
   end, so the first touched segment is found in O(log n). Replay starts at
   the first touched segment of each dirty interval; the segment before it is
   untouched, so its cut, and thus the clean state at the restart, still
   holds.
3. **Replay.** Segments are parsed on the new text from the restart, each in
   a window materialized from the text tree (doubling when a segment reads to
   the window's end before it is cut). After each new segment ending at `t'`,
   the driver checks the **splice condition**: an old segment starts at `t`
   with `map(t) = t'`, and it and the segments after it up to the next touched
   one are untouched. Then they are reused as they are (shared `Arc`), and
   replay resumes at the next touched segment, so scattered edits keep their
   own intervals and the untouched middle is never visited. A replayed
   segment whose bytes and block events equal an old touched segment's takes
   that segment's body (the previous paragraph whose read range reached the
   edited line's first byte is the common case). Without a splice the replay
   runs to the end of the input, with the reason recorded.
4. **Definitions.** The block phase of a segment includes its content pass,
   so its link and footnote definitions are known when it is cut. The index
   withdraws the contributions of every removed segment and adds those of
   every new one, and reports each label whose answer (defined or not, and
   which definition wins) changed.
5. **Remote owners.** Every retained segment whose hosts asked about a label
   whose *membership* changed is queued for its inline phase again; one whose
   label only changed its winner is reported as a semantic change (its tree
   holds the label, `dest=reference(...)`, not the destination). This runs
   once: inline parsing defines nothing, so no label changes again.
6. **Inline.** Each new or queued segment parses its hosts with the new
   definitions. A host whose chunks, columns and bytes equal those of a host
   of the segment it replaces, and whose recorded questions get the same
   answers, takes that host's events instead of being parsed.
7. **Project and commit.** Each parsed segment compiles its nodes (spans
   relative to the segment). The change set lists the text edits, the
   replaced block ranges (old and new) and the semantic changes; positions
   that only moved are not listed, the edit map describes them. The new
   snapshot is published once.

Every step is counted (`Work`): bytes read by block and inline steps, lines
replayed, segments replayed/reused/taken, hosts parsed/reused, index updates,
remote owners, windows materialized, full parses and fallback reasons.

## 6. Rules and the profile

A rule is a construct of the existing tokenizer: its states, its `Starts`
bytes, its position in the flow, text or string choice list. The profile
owns those lists: each entry carries a `RuleId`, its family and the feature
that contributes it, and the profile compiles the enabled entries in their
frozen order into the dispatch tables, together with the data stops of text
and string. A feature that is off removes all of its entries at once, in
every list. Building a profile rejects duplicate ids, a missing feature and an
order that disagrees with the precedence written in
`docs/specs/dialect/conflicts.md`. A rule can be registered with its own step
function (`StateName::Rule`) and needs no change to the driver, the segment
cut or the invalidation (`tests/incremental_rules.rs`).

Rules that look back across blank lines declare a line predicate in the
profile; it is the only rule-specific input of the block driver.

## 7. Positions

Internal coordinates are UTF-8 byte offsets, half-open. Lines end at LF, CR
or CRLF. Nodes inside a segment store spans relative to the segment start;
`Snapshot::blocks` and `node_at` add the segment's start, which the segment
tree yields in O(log n). `document()` builds the canonical AST with absolute
spans in O(n), on request only. UTF-16 offsets convert through the text
tree's summary in O(log n).

## 8. API and errors

```rust
let mut session = Session::open(text, &Profile::dialect());
let snapshot: Snapshot = session.snapshot();          // cheap, immutable, Send + Sync
let applied = session.apply_edits(snapshot.revision(), &[Edit::new(3..6, "猫咪")])?;
applied.snapshot; applied.changes; applied.work;
```

`EditError` is `StaleRevision`, `OutOfBounds`, `NotCharBoundary` or
`Overlap`, each naming the offending edit. A refused batch leaves the
session, its revision and every snapshot as they were. `parse(source)` and
`wire::parse` run `Session::open` and materialize the document.

## 9. Evidence

| Gate | Test |
| --- | --- |
| Target cases E01–E09, P01 | `tests/incremental_targets.rs` over `specs/incremental/targets.json` |
| Three-way equality on fixtures | `tests/incremental_equivalence.rs` (legacy ↔ new full on every fixture; new full ↔ incremental after every edit of scripted histories) |
| Random histories | `tests/incremental_random.rs` (20 seeds × 100 steps in CI; `INCREMENTAL_SEEDS` / `INCREMENTAL_STEPS` for long runs) |
| Work gates | `tests/incremental_work.rs` (1k/10k/100k paragraphs, first/middle/last, two far edits) |
| Rule registration | `tests/incremental_rules.rs` |
| Timing | `examples/incremental_bench.rs` |
| Fault injection | `scripts/correctness/incremental-faults.sh` |
