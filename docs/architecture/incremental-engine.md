# Incremental Parsing Architecture and Target Contract

This document defines the target incremental parsing architecture, component
ownership, plugin boundaries, data and coordinate contracts, checkpoint and
reuse invariants, execution traces, and hand-derived edit scenarios for
`packages/markdown-core-rs`.

## 1. Reference Baseline, Scope, and Symbol-Level Reuse Policy

### 1.1 Primary Reference Revisions Inspected

| Reference | Inspected Revision / Source | Role in This Architecture |
| --- | --- | --- |
| `zed-industries/zed` (`crates/language/src/syntax_map.rs`) | Git commit `e442ac5b7dd64dba7b898dcce325ec5ef79b0d11` (`main`) | Versioned immutable snapshot model (`SyntaxMap` / `SyntaxSnapshot`), anchored edit interpolation (`interpolate`), multi-range invalidation queue (`reparse_with_ranges`), and background-safe tree drop discipline. |
| Zed language documentation (`zed.dev/docs/languages/markdown`, `zed.dev/docs/extensions/languages`) | Live documentation inspected on 2026-11-30 | Layer separation between block structure and injected inline/code regions; confirms why editor syntax highlighting queries are not a Markdown AST oracle. |
| Tree-sitter advanced parsing (`docs/src/using-parsers/3-advanced-parsing.md`) | `tree-sitter/tree-sitter` commit `b5c74b4d907e2b9b8fdc88f914d7abe9144486a1` (`master`); note: `tree-sitter.github.io` HTML page was blocked by browse policy, so the upstream Markdown source in `tree-sitter/tree-sitter` was inspected directly via GitHub API | `InputEdit` byte/point range transformation, structural subtree sharing across old/new trees, and multi-segment `included_ranges` feeding for non-contiguous host content (e.g. blockquote/list continuation lines). |
| `tree-sitter-grammars/tree-sitter-markdown` (`README.md`) | Git commit `41ff24a6c775492c543b09228aeb98d1cd2b3a0f` (`split_parser`) | Split block-pass + inline-pass design over `included_ranges`, and explicit upstream warning that LR/GLR highlight grammars are inaccurate as CommonMark AST oracles. |
| `wooorm/markdown-rs` | Tag `1.0.0`, commit `1506572f9b406431402928f3a8b3df0b4ae2d8f5` (also recorded in `UPSTREAM.md`) | Base state-machine, event-link, `attempt`/`check` rollback, attention delimiter pairing, and bracket label resolution mechanics inherited by `packages/markdown-core-rs`. |
| `github/cmark-gfm` & vendored specs | Tag `0.29.0.gfm.14` (`7fe8904ee31fa24b772ae565c4908b1394850de6`), CommonMark `0.31.2` (`specs/upstream/commonmark/spec.txt`), GFM `0.29-gfm` (`specs/upstream/gfm/spec.txt`), Obsidian Help (`dfcde458732a460b5e50bf2ff9ac7f8a8da1d408`), Pandoc `3.11` (`79568ea91fb371333ca2ca86fa1f62aa363d9325`) | Normative baseline for CommonMark, formal GFM extensions, and the selected Obsidian/Pandoc dialect subset under `docs/specs/dialect/*.md`. |

### 1.2 Explicit Non-Goals and Scope Boundaries

- No migration to Tree-sitter, no Zed/GPUI dependency, no dynamic third-party grammar loading, no inner programming-language parsing inside `CodeBlock` literals, and no UI rewrite.
- No expansion of Obsidian or Pandoc beyond the constructs already specified in `docs/specs/dialect/*.md` and `docs/specs/canonical-ast.json`.
- Existing batch Rust API (`markdown_core::parse`), C ABI (`markdown_core_wire_parse`, `markdown_core_wire_free`, `markdown_core_alloc`, `markdown_core_release`), `MCB4` wire format, and canonical AST schema (`43` node kinds) remain 100% compatible.
- Under `packages/markdown-core-rs`, all module filenames and Rust identifiers obey `tests/names.rs` (no `g`, `j`, or `y` outside `STANDARD` and `OUTSIDE`), `scripts/tools/check-rust-recursion.mjs` (zero unbounded call-graph cycles), `scripts/correctness/check-rust-linear.mjs` (linear full-parse instruction scaling under Callgrind), and `scripts/correctness/check-rust-sublinear.mjs` (sublinear `O(log B)` single-edit instruction scaling under Callgrind).

### 1.3 Symbol-Level Audit of Existing `packages/markdown-core-rs` Modules

| Existing Module / Symbol | Verdict | Architectural Evidence |
| --- | --- | --- |
| `parser::parse` (`src/parser.rs`) | **Replace** as production entry | Allocates one flat `Vec<Event>` across `0..bytes.len()`, runs `heading::settle` and `subtokenize` over the entire document, and passes all events to `to_ast::compile`. Kept strictly in an isolated test/oracle path during migration, then superseded in production by `session::parse_oneshot` / `Session`. |
| `construct::document` (`src/construct/document.rs`) | **Refactor / Scope to Block Replay** | Its container continuation (`ContainerOldBefore`), piercing (`ContainerNewBefore`), directive closer (`CloserAfter`), and lazy continuation logic (`flow_end`) accurately encode the dialect's 5 containers (`BlockQuote`, `ListItem`, `FootnoteDefinition`, `Directive`, `DefinitionBody`), but `resolve` previously merged a whole-document `child.events` stream at EOF. In the incremental engine, block replay runs on bounded block windows between validated checkpoints rather than `0..EOF`. |
| `construct::{flow, frontmatter, block_quote, callout, list_item, task_list_item_check, footnote_definition, definition_term, definition_body, directive_container, directive_leaf, heading_atx, heading_setext, heading, thematic_break, raw_flow, code_indented, html_flow, comment, table, definition, paragraph, block_identifier, content, blank_line}` | **Reuse & Wrap via Profile Gates** | Each construct already owns a `Copy` typed `Step` state machine with deterministic `Starts` byte masks, linear negative-scan memoization (`Tokenizer::barren`), and zero heap closures. Wrapping their entry points behind `DialectProfile` feature gates and block-windowed cursors preserves 100% of the 4,199 fixture edge cases (tab stops, lazy piercing, `\|` table cells, `#id#` rules) without duplicating lexical scanners. |
| `construct::{text, string, character_escape, character_reference, hard_break_escape, raw_text, formula, html_text, autolink, autolink_literal, cross_link, directive_text, label_start_*, label_end, citation, attention, topic}` & `resolve::{Label, Attention, Text, String, Data}` | **Reuse & Route via `InlineLevel` + `RelationIndex`** | Inline constructs already operate over linked physical byte slices with `define_skip` holes for continuation prefixes. Replacing `ParseState.definitions` (`Vec<String>` linear `.contains()` scan!) with `RelationIndex` queries (`O(log D)` lookup + automatic hit/miss dependency recording per `HostId`) makes inline resolution both asymptotically faster and incrementally invalidatable. |
| `to_ast::compile` (`src/to_ast.rs`) | **Adapt to Relative Subtree Lowering** | `Compiler` builds `ast::Node` bottom-up without recursion, handling holes, `\|` unescaping, `\ ` NBSP in scripts, `#id#` attachment, and `\|WxH` dimensions. By lowering each independent block/inline host to **owner-relative** byte offsets (`RelNode` / `TileRecord`) stored in `Arc`, unchanged blocks never rewrite coordinates when earlier edits shift byte offsets. |
| `ast`, `dump`, `wire`, `ffi`, `util::{char, character_reference, classes, constant, properties, tables}` | **Retain & Integrate** | Define the public canonical AST, canonical ASCII dump, `MCB4` post-order encoder, 4-function C ABI, Unicode 17 character classes, HTML5 entity tables, and fault-tolerant YAML frontmatter reader. `parse()` and `wire::parse()` project from the new core. |

---

## 2. Component Ownership and Transaction Protocol

### 2.1 Logical Components to Rust Symbols

Because `packages/markdown-core-rs/tests/names.rs` enforces descender-free Rust identifiers (no `g`, `j`, or `y` outside allowlisted standard words), the table below maps each Section 3.1 logical component to its exact Rust symbol in `crate::session`:

| Logical Component (Spec §3.1) | Rust Symbol (`crate::session`) | Owned State & Sole Writer | Public / Internal Operations |
| --- | --- | --- | --- |
| `Session` / `EditTransaction` | `Session` / `EditTransaction` | Current `Revision`, committed `Snapshot` (`TextStore`, `TileTree`, `RelationIndex`, `DialectProfile`), monotonic `OwnerId`/`HostId` allocators; `Session` is the sole publisher. | `Session::open`, `snapshot`, `submit_edits`; failed transactions drop `EditTransaction` with zero mutation to `Session`. |
| `TextStore` / `PositionMap` | `TextStore` / `PositionMap` | Persistent balanced B-tree rope of `Arc<TextLeaf>` chunks (`512..=1024` UTF-8 bytes) with associative `(bytes, utf16, breaks, starts_lf, ends_cr)` summaries; sorted applied edits. | `O(log n)` byte↔line/UTF-8/UTF-16 lookup, chunk/slice reading without whole-document flattening, shared untouched suffix/prefix subtrees, `old_to_new` / `new_to_old` mapping with `Affinity`. |
| `GrammarProfile` | `DialectProfile` | Validated phase dispatch tables, 256-byte starter bitmaps, interruption matrix, topological rule order from priority DAG, `FeatureSet`, custom `RuleSpec`s, and `ProfileId`. | Validated once in `DialectProfile::build` / `DialectProfile::core`; immutable (`Arc<DialectProfile>`) across revisions. |
| `ParseDriver` | `ParseDriver` | Transaction-private block replay cursor, definition/host diff queues, dirty `HostId` worklist, propagation budget, and `Counters`. | Checkpoint selection, block replay, index update, dirty-host union, inline scan/resolve, convergence check, and atomic commit. |
| `BlockLayer` | `BlockLevel` / `TileTree` | Persistent B-tree sum-tree of `Arc<TileRecord>`s with relative `lead_bytes` + `byte_len` strides, `CheckpointState`s, `read_ahead_bytes`, `InlineHost` descriptors, and relative block skeletons. | Replay from checkpoint to validated splice boundary, `O(log B)` prefix/middle/suffix tree slicing and splicing, emit owner/host/definition diffs. |
| `InlineLayer` | `InlineLevel` | Per-`HostId` immutable `Arc<InlineData>` (owner-relative inline `RelNode` subtrees + recorded `DefKey` probes); transaction-local event/delimiter/bracket stacks during host parse. | Consume ordered physical `RelSlice`s of dirty hosts only, reparse invalidated hosts in full, reuse untouched `Arc<InlineData>` across revisions. |
| `DependencyIndex` | `RelationIndex` | `DefKey -> BTreeMap<(OwnerId, u32), DefCandidate>` + cached winning `EffectiveDef`; `DefKey -> BTreeSet<HostId>` (hit & miss dependents); reverse maps `OwnerId -> Vec<DefKey>` and `HostId -> Vec<DefKey>`. | Atomic withdrawal of deleted/replaced owner contributions, insertion of new contributions, `O(candidates_of_key)` winner recomputation, remote dirty host emission. |
| `Projection` / `ChangeSet` | `OutputView` / `EditDiff` | Lazy/on-demand canonical `ast::Node` and `MCB4` materializer over `Snapshot`; old/new coordinate diffs: one list of changed tiles (`TileDelta`), each with its `OwnerId`, its old and new `Bounds` and its causes (`Text`, `Structure`, `Reference`, `Container`; [editor integration](editor-integration.md) §4.1). | `O(log B)` node/bounds queries on `Snapshot`, incremental `EditDiff` notifications on every `submit_edits`, explicit on-demand `materialize_ast` / `encode_wire` (never implicitly triggered on edit hot path). |

### 2.2 Fixed 8-Step Edit Transaction Order

Every `Session::submit_edits(base_revision, edits)` executes in this strict linear sequence:

1. **Validate & Map Text**: Verify `base_revision == self.current.revision()`; validate every `Edit` in `edits` against the old `TextStore` (in-bounds, UTF-8 scalar boundaries, no overlapping replacements, no duplicate same-offset insertions, no insertion inside or on the boundary of a non-empty replacement in the same batch). If `edits` is empty or every replacement equals the existing slice, return `(self.current.clone(), EditDiff::vacant(base_revision))` with zero parse work. Otherwise build the new `TextStore` rope and `PositionMap` with disjoint dirty intervals.
2. **Restore Checkpoint & Replay Blocks**: For each dirty interval (merging intervals when block replay reaches or crosses the next dirty interval), locate the earliest affected block boundary via `TileTree` (`O(log B)`), stepping back across any predecessor whose `read_ahead_end` intersects the edit, whose blank-line separator was touched, or whose merge/anchor guard (`List`, `DefinitionList`, `#id#`, Setext, pipe `Table`) can interact with the edited lines. A tile farther back that read as far as the edit (`TileTree::reach_tiles`) is a window of its own: the tiles between it and the edit are kept. Replay block rules forward until reaching an aligned old block boundary whose `CheckpointState`, lookahead guard, and post-edit suffix bytes match, then splice untouched `TileTree` slices in `O(log B)`.
3. **Summarize Batch Definition & Host Diffs**: Collect removed `OwnerId`s, newly created/replaced `OwnerId`s, their `DefContribution`s, and added/removed/modified `InlineHost`s. Withdraw all forward and reverse edges of removed/replaced `OwnerId`s and `HostId`s.
4. **Update Effective Definitions**: Apply withdrawn and added `DefContribution`s in `RelationIndex`. For each touched `DefKey` (`LinkRef(normalized)` or `Footnote(normalized)`), select the winning candidate in document order (`earliest (owner_start_byte, local_ord)`). Classify each touched `DefKey` as:
   - *Presence changed* (`None <-> Some`): changes inline AST topology (brackets/emphasis/footnotes).
   - *Winner value changed* (`Some(a) -> Some(b)` with `a != b`): updates resolved target metadata (`E06`).
5. **Merge Direct & Remote Dirty Owners**: Union directly created/modified `HostId`s from Step 2 with remote `HostId`s in `RelationIndex` whose probed `DefKey` changed presence; record remote `OwnerId`s whose winning `DefKey` changed value in the semantic dirty set.
6. **Inline Scan & Resolve**: For each dirty `HostId` in deterministic order, clear its previous `host -> DefKey` edges, feed its ordered physical `RelSlice`s from `TextStore` through the metered inline cursor (`InlineLevel`), record every probed `DefKey` (hit or miss) in `RelationIndex`, resolve delimiters/brackets/bare tokens under the active `DialectProfile`, and store the new `Arc<InlineData>` (owner-relative spans). Because inline rules in Markdown Core never emit `Reference` or named `Footnote` definitions, one pass reaches the exact fixpoint (and any custom rule with bounded monotone cross-phase feedback is capped by a strict finite lattice state).
7. **Project `EditDiff`**: The driver reports its effects: applied `TextEdit`s, the tiles it removed, made and read again, and the hosts a definition change reached. The driver then lists each of those tiles in `EditDiff::tiles` with the causes that hold: it compares the tile's mark (a sum of what the tile shows on its own) and the container heads around it (`session::drive`) in both snapshots, so a tile read again as it was is not listed; from each changed tile it also finds the tiles of a container whose inherited fields changed (`Cause::Container`). Unchanged shifted suffix blocks are described via `PositionMap`, never marked dirty!
8. **Single Atomic Publish**: Advance `Revision` by `+1`, construct the immutable `Snapshot`, commit it to `Session`, and return `(snapshot, diff)`.

### 2.3 Rule Plugin Protocol and Concrete Rust Types

```rust
pub struct RuleCtx<'a> {
    pub profile: &'a DialectProfile,
    pub phase: Phase,
    pub text: &'a TextStore,
    pub window: Bounds,
    pub cursor: usize,
    pub containers: &'a [ContainerMark],
    pub interrupt: bool,
    pub in_table_cell: bool,
    pub index: &'a RelationIndex,
    pub read_max: &'a mut usize,
    pub counters: &'a mut Counters,
}

pub enum StepOutcome {
    Match {
        consumed: usize,
        read_end: usize,
        recast: Option<Recast>,
        defs: Vec<DefContribution>,
        deps: Vec<DefKey>,
    },
    NoMatch {
        failed_read_end: usize,
    },
    Defer {
        phase: Phase,
        read_end: usize,
    },
}
```

- **Progress & Complexity Guarantee**: Every dispatch step in `ParseDriver` either consumes `consumed > 0` bytes, strictly reduces pending container/recast state at the same cursor (`Close` / `Recast` without byte consumption), or falls through to the terminal `Paragraph` / literal `Data` consumer, guaranteeing termination at `EOF`. Negative lookahead memoization (`barren` ranges per construct key) prevents quadratic re-scanning on unclosed delimiters, backticks, formulas, or comments.

### 2.4 Concrete Execution Traces

#### Trace 1: Competing Block Rules (`Paragraph` + `SetextHeading` vs `ThematicBreak` on Edit & Undo — Fixture `E02`)

- **Initial text (`rev = 1`)**: `"Title\n\nend"` (`10` bytes).
  - `OwnerId(1)`: `Paragraph("Title")` at `[0, 5)`, `lead = 0, len = 5`, `HostId(1)` segments `[[0, 5)]`.
  - `OwnerId(2)`: `Paragraph("end")` at `[7, 10)`, `lead = 2` (`"\n\n"` at `[5, 7)`), `len = 3`, `HostId(2)` segments `[[0, 3)]` (relative to `7`).
- **Edit (`base = 1`)**: Insert `"---\n"` at `[6, 6)` → new text `"Title\n---\n\nend"` (`14` bytes).
  - `PositionMap`: `AppliedEdit { old: 6..6, new: 6..10, delta: +4 }`. Dirty interval: `[6, 10)`.
  - **Start-point selection**: Offset `6` falls inside `OwnerId(2).lead_bytes` (`[5, 7)` in old text, immediately after `OwnerId(1)`'s newline at `5`). Because the blank line separating `OwnerId(1)` from `6` was broken (`[5, 6)` is just `"\n"`), driver rewinds to `Checkpoint(0)` before `OwnerId(1)` (`offset = 0`, `containers = []`, `active_leaf = None`).
  - **Line 1 (`[0, 6)` `"Title\n"`)**:
    - `BlankLine` -> `NoMatch(failed_read_end = 1)`.
    - Starter `'T'` skips `'#'`/`'-'`/`'`'`/`'~'`/`'|'`/`':'` rules via 256-byte starter table -> `Paragraph` opens pending `Content` host over `[0, 5)`, consumes `\n` at `5..6`. State: `open_content = true`, `interrupt = true`.
  - **Line 2 (`[6, 10)` `"---\n"`)**:
    - Starter `'-'` with `interrupt = true` queries `DialectProfile` ordered candidates for `'-'`:
      1. `HeadingSetext` (`RuleId::HeadingSetext`, ordered **before** `ThematicBreak` and `ListItem` when `open_content == true`!): scans `---` + `\n`, sees preceding non-empty `Content` (`"Title"`), returns `Match { consumed: 4, read_end: 10, recast: Some(Recast::SetextHeading { level: 2 }), .. }`!
      2. (`ThematicBreak` and `ListItem` are not even needed because `HeadingSetext` wins by priority DAG!)
    - Driver commits `Recast::SetextHeading`: `OwnerId(1)` (`Paragraph`) is retired and replaced by `OwnerId(3)` (`Heading(level = 2)` at `[0, 9)`, `HostId(3)` over `[0, 5)`). `open_content` resets to `false`.
  - **Line 3 (`[10, 11)` `"\n"`)**:
    - `BlankLine` matches `[10, 11)`. At offset `11` (`old_offset = 7`), driver state is `CheckpointState { containers: [], active_leaf: None, prev_anchorable: None }` == `OwnerId(2).entry_checkpoint`!
  - **Splice**: `OwnerId(2)` (`Paragraph("end")`, `Arc<TileRecord>`) is spliced directly! Its `lead_bytes` updates to `2` (`[9, 11)` `"\n\n"` — identical to old `lead_bytes = 2`, so the exact `Arc<TileRecord>` and `Arc<InlineData>` for `"end"` are shared with zero copy!).
  - **Inline pass**: Runs ONLY `HostId(3)` (`"Title"`, `5` bytes). `HostId(2)` (`"end"`) is **not** reparsed!
  - **Published (`rev = 2`)**: `EditDiff` reports `removed_owners = [(OwnerId(1), 0..5)]`, `inserted_owners = [(OwnerId(3), 0..9)]`, while `OwnerId(2)` maps cleanly to `11..14`.

#### Trace 2: Cross-Paragraph Semantic Dependency (`Reference` Insertion, Shadowing, and Deletion — Fixtures `E03` & `E06`)

- **Initial text (`rev = 1`)**: `"A [id].\n\nend"` (`12` bytes).
  - `OwnerId(1)` (`Paragraph` `[0, 7)`, `HostId(1)`) runs inline scan: at `']'` (`offset 5`), `LabelEnd` probes `RelationIndex::has_link_ref("id")` -> `false`, records `deps = [DefKey::LinkRef("id")]` in `RelationIndex::dependents["id"] = {HostId(1)}`, and emits literal `Text("A [id].")`.
  - `OwnerId(2)` (`Paragraph` `[9, 12)`, `HostId(2)`) emits `Text("end")`, `deps = []`.
- **Edit 1 (`base = 1`)**: Append `"\n\n[id]: /a\n\n[id]: /b"` at `[12, 12)`.
  - Block replay starts at `OwnerId(2)` (`offset 9`, since `12` touches `OwnerId(2)`'s end before any blank line), re-reads `"end\n\n"` -> keeps `OwnerId(2)` (`[9, 12)`) and its unchanged `Arc<InlineData>` for `HostId(2)`! Then parses `OwnerId(3)` (`Reference("id" -> "/a")` at `[14, 22)`) and `OwnerId(4)` (`Reference("id" -> "/b")` at `[24, 32)`).
  - `RelationIndex` inserts `(OwnerId(3), "/a")` and `(OwnerId(4), "/b")` under `DefKey::LinkRef("id")`. Winner is `OwnerId(3)` (`"/a"`). Presence changed `false -> true`!
  - `RelationIndex` emits remote dirty `HostId(1)`! (`HostId(2)` `"end"` is NOT in `dependents["id"]`, so `"end"` is NEVER reparsed!)
  - `InlineLevel` reparses `HostId(1)` (`"A [id]."`): `has_link_ref("id") == true` -> produces `[Text("A "), Link(Reference("id"), [Text("id")]), Text(".")]`, resolved target `"/a"`.
- **Edit 2 (`base = 2`)**: Delete `"[id]: /a\n\n"` (`[14, 24)`).
  - Block replay removes `OwnerId(3)` and splices `OwnerId(4)` (`[id]: /b`, now at `[14, 22)`).
  - `RelationIndex::withdraw_owner(OwnerId(3))` removes `OwnerId(3)` from `candidates["id"]`, inspects remaining candidates of `"id"` ONLY (`{OwnerId(4)}`), and promotes `OwnerId(4)` (`"/b"`) as the new winner!
  - Presence stayed `true -> true`, while effective winner changed `"/a" -> "/b"`: `OwnerId(1)` is recorded in `EditDiff::semantic_owners` and `Snapshot::resolve_reference("id")` now returns `"/b"`. Deleting `"[id]: /b"` next flips presence `true -> false`, re-dirtying `HostId(1)` back to literal `Text("A [id].")`.

---

## 3. Data, Coordinate, Checkpoint, and Boundary Contracts

### 3.1 Coordinates and Batch Edit Validation

- **Internal Storage & Spans**: UTF-8 bytes with half-open intervals `Bounds { start, end }` (`[start, end)`).
- **Line Endings**: `LF` (`\n`), `CR` (`\r`), and `CRLF` (`\r\n`, counted as a single line break; edits splitting `\r\n` or joining `\r` + `\n` update the rope's associative `ends_cr`/`starts_lf` summary in `O(log n)`).
- **External `Unit` Conversion**: `Unit::Utf8` counts bytes on the line (`tab = 1 column` in `Scope` per `docs/specs/canonical-ast.md`); `Unit::Utf16` counts UTF-16 code units (`4-byte UTF-8 scalar = 2 UTF-16 units`, all other valid scalars = `1 UTF-16 unit`).
- **Batch Edit Rules**:
  - All `Edit { range, text }` offsets refer to `base_revision`.
  - Disjoint edits may be supplied in any order; `EditTransaction` sorts by `(range.start, range.end)` and rejects:
    - `base_revision != session.snapshot().revision()` -> `SessionError::StaleRevision`
    - `range.start > range.end` or `range.end > old_len` -> `SessionError::OutOfBounds`
    - `!old_text.is_char_boundary(range.start)` or `!old_text.is_char_boundary(range.end)` -> `SessionError::NotCharBoundary`
    - Two edits with overlapping non-empty ranges, or two point insertions at the exact same offset -> `SessionError::OverlappingEdits`
    - A point insertion (`a..a`) at `r.start` or `r.end` (or strictly inside `r`) of another non-empty edit `r` in the same batch -> `SessionError::BoundaryInsertion`
  - On any error, the transaction aborts before mutating `Session`; `snapshot()`, indices, and `revision()` remain intact.
  - Empty batch (`&[]`) or pure identity replacements (`edits.iter().all(|e| old_slice(e.range) == e.text)`) return `(current_snapshot, EditDiff::vacant)` with `0` block/inline work.
  - Pure deletion (`text == ""`) and clearing to empty document (`0..len -> ""`) produce valid snapshots (`Document` at `0..0`, `1:1..1:0`).

### 3.2 Checkpoint State Table

| State Component | Producer | Equality / Splice Check | When Unsavable / Rewind Rule |
| --- | --- | --- | --- |
| `profile_id: ProfileId` | `DialectProfile` | Exact `u64` equality; profile switch invalidates incompatible block/inline caches. | Never unsavable; mismatch forces full reparse under new profile. |
| `at_doc_start: bool` | `BlockLevel` | `true` only at byte `0` (enables `Frontmatter` `---`). | Edits at byte `0` rewind to BOF (`at_doc_start = true`). |
| `containers: Arc<[ContainerFrame]>` | `BlockQuote`, `ListItem`, `FootnoteDefinition`, `DirectiveContainer`, `DefinitionBody` | Pre-hashed + structural slice equality (`kind`, column indent `size`, `blank_initial`, `closed`, `marker`). | Top-level tiles share an empty slice; container-interior tiles carry the exact enclosing open container stack (`Resume::Open`) across tile cuts. |
| `exited: Option<Container>` | `Document::stack` cut boundary | Exact `Option<Container>` equality. | Carries the container frame on `Document::stack` whose token span closed at this cut (`Resume::Exited`), preserving deferred line-start container transitions (such as peer `DefinitionBody` `:`) without syntax-specific flags on `Document`. |
| `flow: FlowState` | `Table` (`FlowState::Table { columns }`, `FlowState::TableRow { columns, sort, cells, text }`), a leaf whose lines are kept as written (`FlowState::Raw(RawLeaf)`: fenced code, a formula block, a comment block, frontmatter, indented code, an HTML block), `Content` (`FlowState::Paragraph`), a leaf of one line that is cut in its text (`FlowState::Line(LineLeaf)`: an ATX heading, the title of a callout header), the header of a callout (`FlowState::Lax`) | Exact `FlowState` equality. | Carries each flow construct that is open at a cut, at the innermost kept container depth: a table across its rows, a leaf across its lines, and a row, a paragraph line, a raw line, an ATX heading or a title across a cut in its line (§3.2.1, and `editor-integration.md` §4.3). `Paragraph` is set exactly when content is open at the cut (the last flow line is `Content`): the next tile reads its first line as a line of that content, or as what interrupts it. `TableRow` is set after a head row (`sort: Rule`, the delimiter row is the next line) and at a cut in a row (`sort` is the row's, `cells` the cells it has before the cut, `text` whether the cut is in the text of a cell). `Raw` keeps what the closing line of the leaf is told from. `Lax` is set where a tile ends after a callout header that the line after goes on in as a lax line. |
| `pos: LinePos` | `scan_tile_once` | Exact equality (`LineStart`, `MidLine`). | `MidLine` is a cut in a line: in a row of a table, after the pipe that closes a cell or in the text of a cell, and in the text of a paragraph line, a raw line, an ATX heading or a title. The piece after it starts in the line, with no container prefix to read, and ends at the end of that line at the latest. |
| `read_ahead_bytes: usize` | `CommentFlow` (`%%`), `DefinitionTerm` (`:`), `BlockIdentifierLine`, the head row of a `Table` (its line and the delimiter row), custom lookahead rules | Edit touching `[tile.start, tile.end + read_ahead_bytes]` reads `tile` again. | Stored directly on each `TileRecord` (`usize`) and summarized (`max_reach`) in `TileTree` internal nodes: `TileTree::reach_tiles` finds each tile that read as far as an edit in `O(log B)` a tile, and each is a window of its own, so the tiles between it and the edit are not read again. |

#### 3.2.1 Container-Interior, Table-Row, and Leaf-Line Tiling & `O(log B)` Transducers

- **Unified Container, Table, and Leaf Cuts**: Across all 5 container families (`BlockQuote` / `Callout`, `List` / `ListItem`, `FootnoteDefinition`, `DirectiveContainer`, `DefinitionList` / `DefinitionBody`) at arbitrary nesting depth, as well as inside `TableBody` (`FlowState::Table { columns }`) and inside each leaf whose lines are kept as written (`FlowState::Raw(RawLeaf)`), `scan_tile_at` cuts per interior block, per `TableRow`, and per line of the leaf into `O(1)`-line pieces. One state machine reads the lines of all six raw leaves (`construct::raw_lines`): what a line is to the leaf (its closing line, one more line, or the line that closes it within) is told by `RawLeaf`, and a closer that the text alone tells (the `---` of frontmatter, the `%%` of a comment block) is asked of a summary of the lines that the text keeps (`util::line::LineScan` in `TextStats`), so no opener reads to its closer. A piece is the unit that is read and kept (`TileRecord`); a syntax tile is the pieces of one line, or of one chain of containers, and is what `tile_count`, `tile_bounds_at` and `EditDiff::tiles` speak of.
- **Paragraph lines**: The content of a `Paragraph`, and the text of a setext `Heading`, is cut at every line start that is known to go on with it: content after content with no container opened between them (`runs_on` on the unresolved `Content` events while lines are fed, `went_on` on the resolved events of the last pair). A line is known to go on once the line after it is fed, so a tile reads at most the two lines after it to place its cut (`read_ahead_bytes`); when the tile ends before that second line because it opens a container, the line still counts as read, and a tile that is read again and reads the same keeps its record with what was read now. Each such tile holds its lines as one `TileNode::Leaf { node, resumed, seam, open, lines: LeafLines::Text { .. } }`; a tile whose paragraph goes on exits in `FlowState::Paragraph` and holds the line ending that the next line follows, and the next tile reads its content as `Content::Prose` (no definition is tried there). The last line of a setext heading and its underline are one tile, so the head fields of the whole node (heading level, trailing attributes, block identifier) are those of its last piece. A line that is cut in pieces is cut in no attributes that could end it (`attributes::line_open`: a brace whose attributes the cut stops, or which end at it), so the piece with the underline holds them whole. Content whose definitions are not settled where a cut would be (a definition that the cut stops, or content that holds definitions alone) is not cut there: the scan retries with no cut before a floor that moves on by twice the bytes it moved before, so a content of `L` lines is read `O(log L)` times at most. Where the definitions that a content starts with end and its paragraph starts, the cut is forced (`chain_break`), and a setext-shaped first line of the tile after it is content, as CommonMark 4.3 and 4.7 read it.
- **One node from its pieces**: `ScopeDriver` fuses the `Leaf` peers of a scope with the same rule that fuses rows (`peer_fuses`: `RightBorder::Leaf` with `LeftBorder::LeafLines`) into one `Paragraph`, `Heading`, callout title, or raw leaf. A line ending is a node of its own (`SoftBreak`, `LineBreak`) in the piece that it ends, so no text node spans two pieces of whole lines and fusing concatenates children; where a line is cut in its text, the nodes that are open at the cut are counted (`LeafLines::Text::spans`, a `Balance` that sums up in `TileStats`) and the last nodes of the piece before take the first of the piece after as theirs (`tree::leaves`, `read::scan`), raw text that goes on through pieces included (`shared`). The lines of a raw leaf are text that is concatenated (`LeafLines::Raw`). `tile_nodes` lists the node as the innermost `NodeHead` (a shell of the leaf) with the tile's inline nodes in `nodes`.
- **Table rows**: Whether a line is the head row of a table is told before the line is read (`construct::table::head`): the cells of the line are asked of the text, which keeps of each stretch of a line what it is to a table (`util::row::RowScan` in `TextStats`: its pipes, what it starts and ends with, and where a delimiter row is after it from each place before it, which sums up over the parts of a line), the containers of the line after it are read (`document::lead`), and that line is asked the same way whether it is a delimiter row of as much cells. A line that is no head row, and one that is no term of a definition, is so told from where it starts, however long it is: the window of a tile ends where it does, and the tokenizer asks the text past it (`ParseState::row`, `ParseState::at`), which counts for how far the tile read (`Tokenizer::note_far`). A lax line after open content is a head row when the delimiter row is in the containers that are open, as the content is. No tile holds the alignments of the whole table: each piece of the delimiter row keeps those that its cells tell (`TileNode::TableStart::flows`, `TileNode::TableRule::flows`), and a read that shows columns of the table asks the pieces that hold them, which are found by the cells before each piece (`Reader::flows`, `O(log B)` for each of `O(log B)` pieces). A row is cut after an unescaped pipe that closes a cell, where the cells closed since the start of the row are a multiple of `ROW_CELLS` (64) and the piece is half of `ROW_BYTES` (1 KiB) by then, or the piece is `ROW_BYTES` long, and content follows in the line: a cut at a count of cells is not moved by a character typed in a cell before it, and no piece that its row goes on after is less than 512 bytes. A row in more than one tile is a container of the tile items (`OpenHead::TableRow`, `CloseTail::TableRow`) whose peers are its cells, and reads as a `NodeHead` whose shell is the `TableRow` (`slot` tells whether it is the head row, `offset` the column of its first cell here) in one whose shell is the `Table`, with the columns that the tile has cells in. A pipe typed or deleted in a row moves the cells after it to other columns, so the tiles of the row after it are read again; an edit in the head row or the delimiter row reads the first tile of the head row again, which asks the text for the two lines.
- **Cross-Tile `Resume` & `FlowState` Lifecycle**: `ContainerState.resume` (`Resume::Local`, `Resume::Open`, `Resume::Exited`) models container frames in `Document::stack`, while `Tokenizer.flow` (`FlowState::Idle | Table | TableRow | Raw | Paragraph | Line | Lax`) resumes each open flow construct uniformly via `document::prepare_tile`: one state per construct that is open, and one step that goes on from it (`table::Step::Resume`, `raw_lines::Step::Resume`, `heading_atx::Step::Resume`, `callout::Step::Resume`).
- **Non-Recursive Bracketed `TileItem` Stream**: Each `TileRecord` stores `Arc<Vec<TileItem>>` (`Open(OpenHead)`, `Node(TileNode)` including `TableStart`/`TableRule`/`TableRow` and `Leaf`, `ItemStep`, `Close(CloseTail)`) with tile-relative `Bounds`, avoiding any `<Node as Clone>` recursion while assembling nested containers, tables, and leaves iteratively in the one walk of `ScopeDriver` (`session/drive.rs`), which also reads one tile for `tile_nodes`.
- **Generalized `TileStats` Monoids**: Internal `TileTree` nodes combine, for the stretch below each, the borders of its scope at the depth where it starts and ends (`ScopeStats::first: LeftBorder`, `last: RightBorder`: what a peer is to the peer before it and what it leaves for the one after, of a list, a definition list, a table, a leaf, and a `#id#` identifier line), a `Balance { closes, opens }` (the containers that a stretch closes of those open where it starts, and those it leaves open: a stretch has no depth of its own, and its depths are told from the depth where it starts or ends), the same count for the inline nodes that a cut in a line leaves open (`spans`, `paired`, `shared`), and the runs of item bodies and of definitions at the least deep scope (`BodyRun`, `DefRun`), which compose across arbitrary nested sublists (`closes > 0` and `opens > 0`), so `block_count()`, `block_bounds_at(idx)`, and the walks that find where a list, a table or a leaf starts and ends (`TileTree::run_back`, `run_ahead`) all execute in strict `O(log B)`.
- **A tile of much pieces is not walked**: `TileStats` sums up, for the pieces that end in a stretch, a `Seal` (the sizes and the marks of the pieces, each times a power of one base modulo `2^61 - 1`, so the seal of a stretch is that of its parts) and a `TokenRun` (how much tokens they have read as one: text that a piece ends in and the next goes on with is one). Two tiles are told apart by their seals (`Part::same`), the pieces of a tile that are not as they were are found by a search over the seals of its first and of its last pieces (`TileTree::same_run`), and two tiles that are cut otherwise are compared by reading those pieces alone (`Reader::reads_as`). The walk that tells the containers around a tile (`Reader::around`) reads its first piece and its last, and passes the pieces between them by their summary (`ScopeDriver::pass`): they start in a line and end in it, so they open and close no container. `partner_of` finds the piece of a token from the counts of the summaries and reads that piece alone, and the piece at the other end of a container. What a tile probed is asked of the pieces that the transaction told of (`Effects`), since a piece that probed a definition which is another is one of them.
- **`O(k log B)` Remote Host Lookup**: `RelationIndex` records the owning tile `OrderKey` alongside each dependent `HostId`, and `TileTree::tile_at_order_key` binary-searches monotonic `OrderKey`s in `O(log B)` without walking untouched tiles. Remote reference dependents are listed in `EditDiff::tiles` with `Cause::Reference`. A container field that changes (`List.tight`, `Table` columns, a fence's `closed`, opener attributes, a block identifier) lists every tile of that container with `Cause::Container`, which costs the container's tiles: the diff is output-sensitive there, not `O(log B)`.

### 3.3 Inline Spans, `InlineHost` Boundaries, and Lines That Are Tied

By CommonMark `0.31.2` §3 ("Blocks and inlines") and `docs/specs/dialect/{base,code,emphasis,links-and-images,comments,formulas}.md`:
- Block structure takes unconditional precedence over inline structure.
- Backtick code spans (`` ` ``), emphasis/mark/strikethrough/script delimiter runs (`*`, `_`, `~~`, `==`, `++`, `^`, `~`), brackets (`[`, `![`, `[^`, `^[`, `[[`), inline formulas (`$`, `$$`, `\\(`), inline comments (`%%`, `<!--`), and trailing `\` escapes are bounded strictly to the `InlineHost` (`Paragraph`, `Heading`, `Callout.title`, `TableCell`, `Definition.term`, `DirectiveLabel`) produced by `BlockLevel`.
- An unclosed backtick, bracket, or `*` at the end of a paragraph becomes literal text at that paragraph's end; it can never consume a blank line or join the next paragraph unless a block-level edit deletes the blank line.

Inside one paragraph an inline construct may span lines, and the lines are tiles of their own (§3.2.1). A host is one tile's share of the paragraph, so the tiles are regrouped until no construct could span two of them:

- **Loose ends.** Each line, read alone, records `SpanEnds { offers, shows }` (`tokenizer.rs`), one bit per sort of marker. `offers` are openers that found no partner in the line: an attention run that can open, by its marker (`attention::resolve`, top-level sequences only); a label start that no `]` followed (`LABEL`); a run of `n` backticks that no run of `n` closed (`ticks(n)`); a citation key that ends the line (`KEY`); and, for any other construct that the end of the text stopped (`Miss::Exhausted`), the bytes that could end it, by the byte that it starts at (`SpanEnds::waits`: `<` waits for `>`, `(` for `)`, `$` for `$`, a label end for `)`, `]`, or `}`, and so on), or `MORE` when that byte tells nothing. `shows` are closers that found no partner: an attention run that can close, one that opens a pair in the line and could close too (it would close what a line before opened), a `]` with no start, and a `[` that starts the line; and, whatever the bytes are read as, every run of backticks by its size and every byte that ends a construct, by its sort (`SpanEnds::lexical`).
- **The rule.** No lines are read as one for what their loose ends could come to: what the end of a line stopped is asked of the text after it, on a view of the text (`ask`), and the lines are read as one only where it forms there. A scan (code, a title, a destination, raw HTML, a formula, `%%`: `SCANS`) reads each byte but its closer as it is, so its line is read with the first line after it that shows that closer, found by the summaries below, and the lines between are not read. What waits for a byte that each byte after could turn (`WAITS`), and what reads on where a line was cut in it (`MORE`: a literal address, a run of markers), is read with the text right after it, and with as much again while it goes on. A word that a cut ends scans for the first text that is not all letters and digits (`NAME`): an address could go on from the word there, or start in it. Attributes that end the line of a heading are read with the text of their line, since a token of the text before can end in them. The answer is one of four (`Verdict`): the construct forms, and the lines from its first to its last are read as one tile (`bond`), which keeps each line as the record that it is alone (`TileRecord::alone`), so that the lines are tiles again with no line scanned anew when it forms no more (`part`); raw text that forms is told to the lines instead, and none of them is read as one with another; a token that ends in the attributes of a heading makes the heading one tile, since what those attributes are is told by all of its text; the text refuses it, and the line is read without it; or it is left as the line reads it. A resumed line with no text (attributes on a line of their own before a setext underline) is read with the line before it, whose ending it changes.
- **Markers that pair across lines.** Runs of attention markers, brackets, and what a bracket of citations holds as its own (a key, a `;`), and a key that ends a line with the bracket that starts the next, are read as one for none of that (`COUPLES`): each line is read alone, and the markers of the lines that such ends tie are paired as those of one text (`couple`). The brackets are walked once in the order of the text (`brackets`, `paired`): each line is told the label starts that are open before it, as much as it closes, with what each holds so far (`CiteScan`, which sums up over lines that are not walked), and tells what each `]` makes of the start that it closes; a line with a `;` or the first key of a section of a group of citations is told the group that it is in (`Floor`), and reads the citations that it holds. A key that ends a line is a start that the first bracket of the next text alone can close (`Brackets::author`): that text is told of the key (`tailed`), tells whether its bracket is the tail of it (`heads`), and each of the two lines holds its half of the cite. The cite of such a key has both of its delimiters in the text after it, so the line of the key counts it as no node that it opens with a delimiter, and the line of the bracket as none that it closes with one (`Brackets::mute`, `LeafLines::Text::mute`): the tokens of the bracket pair as those of one text do. The runs are then paired by the one rule that pairs the runs of a text (`attention::pair`), each run in the innermost node of a label that it is in and, in a group of citations or the tail of a key, in the part of a citation that it is in (`runs`): a key or a `;` between two runs ends the part, on whatever line it is. A line whose markers pair otherwise so than its text alone pairs them is told how (`Told`) and read again, alone; a line with no such end is neither read nor walked, so what is between two markers that pair is as it was.
- **Summaries.** `TileStats::span: SpanRun { lead, lead_whole, tail, tail_whole }` is the union of `shows` over the leading lines of a paragraph in a subtree and of `offers` over its trailing ones, an associative summary like the others of `TileStats`. `Lines::shower` finds the first line after a tile that shows what it scans for with `run_ahead`, and `dependents` the lines before an edited line whose answer that line could change, with `run_back`. `tied` finds the lines whose markers pair with those of a line, for `couple` alone: what a line before offers and a line after shows (the meet of the two summaries) pairs those two across the lines between.
- **The transaction.** Pass one reads the edited tiles line by line. `unite` then asks each line that was read, and each line before those whose answer they could change (`settle`, `dependents`), pairs the markers that pair across lines (`recouple`), and reads the lines of each construct that formed as one tile (`hulls`, `bond`), until none is left; a tile that read lines as one and that an edit touches, or that could hold what formed no more, is read line by line again (`part`) and asked anew. What the passes did composes by owner (`Effects::then`), so `EditDiff::tiles` lists a tile that took lines in as changed and those lines as removed. A window keeps each tile that is read again as it was, as the record that it was (`Stretch`); between such tiles an old and a new tile that start at one place are one owner, and those between them pair in order.

Known limits of this rule, which are costs and not errors: a scan is read with the first line that shows its closer whether or not that byte closes it, so `[x](u "` typed in a long paragraph reads the line of its next `"` once, and reads no line as one with another unless the title forms; a construct that forms over many lines and is no raw text is one tile from its first line to its last; and a token that ends in the attributes of a heading makes the heading one tile, however long its line is.

---

## 4. Hand-Worked Derivations of the 6 Required Scenarios (Spec §5)

1. **10,000 independent short paragraphs, edit 1 kanji in paragraph 5,000**:
   - *Start point*: `Checkpoint` immediately before paragraph 5,000 (`O(log 10000)` lookup in `TileTree`; paragraph 4,999's blank line and `read_ahead_bytes == 0` are untouched).
   - *Replay bound*: Exactly paragraph 5,000 + its trailing blank line (**2 lines**, well below `<= 16`).
   - *Reused entities*: Paragraphs `0..4,999` and `5,001..9,999` keep pointer-identical `Arc<TileRecord>` and `Arc<InlineData>` via `TileTree` prefix/suffix slices.
   - *Remote invalidation*: `0` owners (`RelationIndex` untouched).
   - *Equivalence*: Byte-identical AST and canonical dump to fresh `parse()`.

2. **Type then delete Setext underline `---` char-by-char on the line after a paragraph**:
   - *Initial*: `"Title\n\nend"`. Typing `-` at line 2 (`"Title\n-\n\nend"`):
     - Rewinds to before `"Title"` (`offset 0`), replays `"Title\n-\n\n"`: single `-` on line 2 after `"Title"` matches `SetextHeading(level = 2)`! Splices `"end"` at `offset 9`.
   - Typing second `-` (`"--"`), third `-` (`"---"`): each step rewinds to `0`, replays 3 lines, keeps `Heading(level = 2)`, splices `"end"`.
   - Deleting `-` three times back to `""` (or deleting `---\n`): rewinds to `0`, replays `"Title\n\n"`, restores `Paragraph("Title")`, and splices `"end"` (`Arc::ptr_eq` preserved across every single keystroke!).

3. **Delete closing `~~~` fence of a BOF fenced code block (`E04`)**:
   - *Initial*: `"~~~\nx\n~~~\n\nafter"`. Delete `[6, 9)` (`"~~~"`).
   - *Start point*: `offset 0` (edit is inside `OwnerId(1)` `CodeBlock` `[0, 9)`).
   - *Replay*: Opens `RawFlow(fence = '~', len = 3)` at `0`. At old splice candidate before `"after"`, new state has `active_leaf = Some(RawFlow('~', 3))` while old checkpoint had `active_leaf = None` -> splice rejected! Replays to `EOF` (reason recorded as `UnclosedLeafToEof`, NOT `full_fallback`!).
   - *Invalidation*: Old `"after"` `Paragraph` owner is deleted along with any definitions/reverse edges it held; result is one unclosed `CodeBlock(closed = false, literal = "x\n\n\nafter")` matching fresh `parse()`.

4. **Insert `[id]: /x` at EOF making unresolved BOF `[id]` valid, then undo (`E03`)**:
   - *Initial*: `"A [id].\n\nend"` (`HostId(1)` recorded miss `DefKey::LinkRef("id")` in `RelationIndex`).
   - *Insert `"\n\n[id]: /x"` at EOF*: Block replay starts at `"end"`, keeps `"end"`'s `Arc<InlineData>`, adds `Reference("id" -> "/x")`. `RelationIndex` flips `"id"` `None -> Some("/x")`, marking remote `HostId(1)` dirty! `InlineLevel` reparses ONLY `HostId(1)` (`"A [id]."` -> `Link`), leaving `"end"` untouched!
   - *Undo (delete `"\n\n[id]: /x"`)*: `RelationIndex::withdraw_owner` flips `"id"` `Some -> None`, marking remote `HostId(1)` dirty; `HostId(1)` reparses back to literal `Text("A [id].")`, `"end"` still untouched.

5. **Insert space in blockquote prefix of a multi-line inline span (`E05`: `> *a\n> b*` -> `> *a\n>  b*` or `b` -> `c`)**:
   - *Start point*: Top-level `Callout` block at `offset 0`.
   - *Replay*: Replays the 2-line `Callout` (`[0, 10)`), emitting one `Paragraph` `InlineHost` with two physical `RelSlice`s (`"*a\n"` at `[2, 5)` and `" b*"` at `[7, 10)` or `"c*"` at `[7, 9)`), skipping the line-2 `"> "` container prefix hole `[5, 7)`.
   - *Inline pass*: Tokenizes the 2-segment logical stream into a single `Emphasis` spanning `[2, 10)` (or `[2, 9)`), mapping every child `Text` node back to its exact physical byte range excluding `"> "`. Any blocks after the blockquote splice cleanly!

6. **Single batch editing both first and last short paragraph (`E07`)**:
   - *Batch*: `[Edit(para_3), Edit(para_{N-2})]` in 100,000 paragraphs.
   - *Text & Map*: Validated once; rope updates two `O(log N)` root-to-leaf paths; `PositionMap` records 2 disjoint dirty intervals `I_1` and `I_2`.
   - *Replay*: Driver replays `para_3` (**2 lines**), splices at `para_4`; slices `para_4 .. para_{N-3}` (`99,994` blocks!) in **`O(log N)`** from old `TileTree` without visiting them; jumps directly to `checkpoint_before(para_{N-2})`, replays `para_{N-2}` (**2 lines**), and splices `para_{N-1}..para_N`!
   - *Totals*: `<= 4` block lines replayed, `2` inline hosts reparsed, `0` full fallbacks, `99,998` paragraphs `Arc`-shared!
