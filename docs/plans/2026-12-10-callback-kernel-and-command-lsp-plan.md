# Callback Kernel, Sublinear Local Editing, and Command-LSP Landing Plan

This execution plan lands the target architecture and code-level blueprint
defined in
[`docs/architecture/callback-kernel-and-command-lsp.md`](../architecture/callback-kernel-and-command-lsp.md)
across `packages/markdown-core-rs`, `packages/markdown-core-oracle` (dev-only
differential reference crate), `packages/markdown-core-lsp`, and the Swift,
Kotlin, and ECMAScript bindings.

Every stage below is a self-contained, **CI-green** pull request slice:
- Stages 1–3 build and test `src/contract.rs`, `src/kernel/*`, and
  `src/element/*` under `#[cfg(test)]` against the independent differential
  oracle **without** running two active state machines in the production entry
  path.
- Stage 4 performs the single atomic production cutover, freezes the legacy
  batch parser into `packages/markdown-core-oracle` (`[dev-dependencies]` only),
  deletes every superseded file from `packages/markdown-core-rs/src/`, removes
  `LISTED` and `PER_TILE`, and activates all hard Callgrind sublinear gates.
- Stage 9 closes the migration with a section-by-section audit against
  `callback-kernel-and-command-lsp.md`.

---

## Stage Checklist

### Stage 0 — `L1` Namespace Alignment, Acyclic Tier Gate, Coordinate Closure (`G4–G6`), and Diagnostic Locality Harness

- [ ] Promote `packages/markdown-core-rs/src/session/{text.rs, sum.rs}` to top-level `packages/markdown-core-rs/src/{text.rs, sum.rs}` (`L1`, retaining `pub use crate::text::{SourceText, TextEdit, Unit};` in `src/session/mod.rs` for zero breaking public paths), and extend `src/text.rs` (`TextStats`, `SourceText`, `Unit`) with `Unit::Utf32` (`G4`), `SourceText::line_end(line)` (`G6`), and the 11-bit `CloserMask` (with 9-byte leaf-boundary prefix/suffix fusion for mid-line HTML closing tags `-->`, `?>`, `]]>`, `</script|pre|style|textarea>`), keeping all UTF-16 and UTF-32 code-unit arithmetic isolated to `src/text.rs`.
- [ ] Extend `scripts/tools/generate-features.mjs` to generate `Feature::name(&self) -> &'static str` and `Feature::from_name(name: &str) -> Option<Self>` from `docs/specs/features.json` (`G5`), removing `Debug`-string matching in `packages/markdown-core-lsp/src/server.rs`.
- [ ] Encode the 8-tier acyclic DAG (`L0 {ast, contract}` <- `L1 {text, sum, util}` <- `L2 kernel` <- `L3 element` <- `L4 session::{profile, tree, scope, index, driver}` <- `L5 session::{read, context, command, format}` <- `L6 {wire, ffi}`) into `packages/markdown-core-rs/tests/modules.rs` `FORBIDDEN`:
  - Forbid **every** `src/element/*.rs` and `src/kernel/*.rs` from importing `crate::session::*` (zero exceptions, since `RopeCursor` and `SumTree` live in `crate::{text, sum}`), forbid `src/element/<a_rule>.rs` from importing any sibling `src/element/<b_rule>.rs`, and forbid `src/kernel/*` from importing `crate::element::*`.
- [ ] Add the new adversarial shapes (`repeated-bof-insert`, `repeated-midpoint-insert`, `duplicate-def-winner-edit`, `fenced-info-edit`, `callout-header-edit`, `trailing-anchor-attach`, `wide-table-body-pipe` at `40,000` cells including full rows `row_cells == table_cols`, `wide-cell-pipe-split` splitting `*a ... b*` across a multi-piece cell, `wide-table-col-count-change`, `setext-underline-toggle`, `long-dest-line`, `long-attr-line`, `long-wide-backtick-code`, `loose-end-paragraph` including BOF `*` and `[` insert/delete, `nested-cross-pairs` covering `**a\n` × `K` / `b**\n` × `K` and nested `[a\n` × `K` / `b]\n` × `K` including BOF `*` and `[` insert/delete plus midpoint and EOF edits, `deferred-closers-single` covering `*a [` + `b* ` × `K` with and without trailing `]` at BOF, midpoint, and EOF, `deferred-closers-nested` covering `*a ` × `K` + `[ ` + `b* ` × `K` at BOF, midpoint, and EOF, `toggle-leading-backtick`, `toggle-leading-emphasis`, `unclosed-bof-fence-toggle`, `eof-append-under-unclosed`) to `packages/markdown-core-rs/tests/shapes/mod.rs`:
  - Run **immediate correctness and oracle equivalence** on all new shapes in `tests/edits.rs` (including dedicated `eof_edits_under_unclosed_openers` differential fuzzing), keeping Stage 0 100% CI-green.
  - Record diagnostic baseline instruction counts in `examples/sublinear.rs --report-pending` (including per-position maxima for `SPREAD`) **without** adding temporary exemptions; hard Callgrind enforcement activates in Stage 4 once the kernel and index cut over.
- [ ] Verify Stage 0 with `cargo test --workspace --locked` and `pnpm verify`.

### Stage 1 — `L0` Vocabulary (`TapeRec` + `TapeAux`), `L1` `RopeCursor`, and `L2` Callback Kernel (Test-Isolated)

- [ ] Create `packages/markdown-core-rs/src/contract.rs` (`L0`) defining `RuleId`, `Phase`, `MarkRole`, `MarkState`, `DefKey`, `DefRecord`, `Miss`, `EXIT_FOLDED`, `#[repr(C)] ElemState` (`assert!(size_of::<ElemState>() == 16)`), `#[repr(C)] TapeRec` (`assert!(size_of::<TapeRec>() == 16)`), and `TapeAux { states: Box<[ElemState]>, mates: Box<[u32]>, texts: Box<[Box<str>]>, attrs: Box<[Attributes]> }` (so every `RecTag::Enter` owns a full 16-byte `ElemState` and local mate `Exit` index via `TapeRec.link`), obeying `tests/names.rs` (`g`/`j`/`y`-free identifiers).
- [ ] Implement `RopeCursor<'a>` in `packages/markdown-core-rs/src/text.rs` (`L1`) reading directly across `512..=2048`-byte `Arc<TextLeaf>` slices plus `O(log N)` `LineScan`, `RowScan`, and `CloserMask` queries.
- [ ] Create `packages/markdown-core-rs/src/kernel/{mod.rs, probe.rs, table.rs, pair.rs, inline.rs, run.rs}` (`L2`, gated under `#[cfg(test)]` until Stage 4 cutover so production runs only one engine at a time):
  - `ElementSpec`, `ByteMask`, coordinate-free `StackBra`, `BraEntry` (`Bra(StackBra) | LinkBarrier` with unconditional idempotent `LinkBarrier · LinkBarrier = LinkBarrier` independent of `below`), `StackDelim`, `DelimEntry` (`Delim(StackDelim) | ScopeFloor { piece_owner, local_ord } | WordBreak` with zero deferred closers), `CrossMate`, `BraState`, `DelimState`, `BraFlow`, `DelimFlow`, `SpanOps` / `SpanAhead`, `FlowKind` (distinguishing `RawLeaf { concrete: true }` vs `code_indented` `RawLeaf { concrete: false }`), `BlockProbe`, `ProbeOutcome` (`Claim`, general `FoldPrior`, `Miss`), `ContOutcome`, `InlineProbe`, `InlineOutcome`, `BarrenCache`, unified two-stage `Kernel::run_inline_host` (`BraStack` -> confirmed-scope online `DelimStack` -> `PostText`), and the exact 6-step `Kernel::step_line` protocol (running active `RawLeaf` / `TableRows` `cont` *before* generic `BlankLine` closure, setting `prior_peer = None` whenever `is_lazy || pierced`, and tearing down inner containers on intermediate `ContOutcome::Close`).
  - Live 256-byte `PhaseTable` compiled from active `ElementSpec`s and topological `before`/`after` constraints.
- [ ] Add unit and property tests verifying that reordering or disabling any `RuleId` immediately governs `PhaseTable` dispatch, and that `TapeRec` leaf records partition `[0, piece_len)` without gaps.

### Stage 2 — Port All Container and Block Elements to Isolated `src/element/*.rs` Callbacks + `block_skeleton` Harness

- [ ] Implement isolated `ElementSpec` modules (`L3`, `#[cfg(test)]` until Stage 4) for the five containers under `packages/markdown-core-rs/src/element/`:
  - `quote.rs`, `list_item.rs` (+ `task_check.rs`), `footnote_def.rs`, `directive_box.rs`, and `def_body.rs` using `BlockHooks::{open, cont}` on `RopeCursor` with zero scratch child `Tokenizer` allocations (`G-PERF-6`).
- [ ] Implement isolated `ElementSpec` modules for all block/flow leaves and `FoldPrior` transforms:
  - `blank_line.rs`, `frontmatter.rs`, `code_indented.rs` (retaining interior blank lines followed by `>= 4`-col indented lines in the same container scope while returning `ContOutcome::End` on trailing blank lines), `callout.rs`, `raw_fence.rs`, `formula.rs` (block mode), `html_flow.rs` (types 1–5 retaining blank lines; types 6–7 ending on blank lines), `heading_atx.rs`, `heading_setext.rs` (`ProbeOutcome::FoldPrior`), `thematic_break.rs`, `directive_leaf.rs`, `comment.rs` (block mode), `block_id.rs` (`ProbeOutcome::FoldPrior`), `def_term.rs`, `table.rs`, `reference_def.rs`, and `paragraph.rs`.
- [ ] Build `packages/markdown-core-rs/tests/block_skeleton.rs` (strip inline children of every `InlineHost` to exact host byte slice lists `Vec<Bounds>` plus container/leaf `Kind` shells, attributes, anchors, list `tight`, fence `closed`, and `DefRecord`s) and verify 100% block-skeleton equivalence between `kernel` and `oracle::baseline_parse` across all `4,199` shared fixtures, `676` upstream examples, and dedicated regression cases:
  - Lazy-line cases: CommonMark Example 93 (`> foo\n---`), CommonMark Example 63 (`> foo\n===`), lazy `#id#` and `{attrs}` lines, non-lazy `> foo\n> ---`, blank lines in lazy containers, and intermediate `:::` container closers.
  - Raw-leaf blank-line cases: interior blank lines inside fenced code (```` ```\na\n\nb\n``` ````), `$$` formula blocks, HTML blocks (types 1–5 vs 6–7), frontmatter, `%%` comment blocks, and indented code blocks (both interior blank lines and trailing blank lines excluded from `CodeBlock.literal`).

### Stage 3 — Port All Inline Elements, Mode-Exact Seam Monoids, Unified `L2` Pairing, and Pre-Cutover `piece_seams` Harness

- [ ] Implement isolated `ElementSpec` modules for all inline atoms, delimiters, and bracket constructs under `packages/markdown-core-rs/src/element/` (querying multi-piece closers and resource suffixes solely via `probe.ahead: SpanAhead<'_>`):
  - Atoms: `escape.rs`, `char_ref.rs`, `hard_break.rs`, `raw_inline.rs`, `autolink.rs`, `autolink_literal.rs`, `html_inline.rs`, `formula.rs` (inline mode), `comment.rs` (inline mode), `cross_link.rs`, `directive_inline.rs`, `topic.rs` (enforcing Unicode `TopicPart::{None, Other, Word}`, single-`/` segment lookahead, `#` and `://` suffix rejection for `#a#b` and `#https://example.com`, and exact suffix lookahead in `read_to`), `attributes.rs`.
  - Paired delimiters & brackets: `attention.rs` (`*`, `_`, `~~`, `~`, `^`, `==`, `++` honoring `Feature::LooseFlanks`) and `bracket.rs` + `citation.rs` (`[`, `![`, `[^`, `^[`, `[...]{.attrs}`, `[@cite]`).
- [ ] Implement the mode-specific seam-fusing closer monoids and two-stage associative coordinate-free `(popped_bras, pushed_bras)` + `(popped_delims, pushed_delims)` stack-transfer summaries in `src/session/scope.rs` (`G-PERF-4`):
  - `TickRunStats` separating boundary `lead_ticks`/`tail_ticks`/`all_ticks` from strictly interior `inner_small: u64` (`1..=64`) and `inner_max_large: u32` (`> 64`, backed by `LargeTickIndex`) so boundary fragments never pollute OR bitmaps.
  - Escape-insensitive `RawUnescapedClose` (`-->`, `?>`, `]]>`, `%%`) and `AutolinkClose` (`>` vs `<`, space, ASCII control per `autolink.rs::url_inside`, where `\` is literal), plus escape-parity `[EscCloseStats; 2]` (`$`/`$$`/`\)`, link titles, attributes), `[RawDestStats; 2]` (enforcing `RESOURCE_DESTINATION_BALANCE_MAX = 32` from `util/constant.rs:235`), `CrossMate` endpoint links, `BraFlow` (with idempotent `LinkBarrier · LinkBarrier = LinkBarrier` independent of `below`), and `DelimFlow` (`popped_delims` and `exposed_delim_close_mask` covering dual-flanking `can_open && can_close` runs whose backward search reached `S.start` before opening an internal pair—zero content hashes, zero absolute stack counts, and zero deferred closers).
- [ ] Wire the single `L2` two-stage `Kernel::run_inline_host` engine (Stage A `BraStack` resolving lexical atoms & brackets first with unconditional idempotent `LinkBarrier`, followed by Stage B `DelimStack` pairing attention delimiters online strictly within confirmed `FormedBracket` `ScopeFloor`s where unformed `[` / `]` are transparent text, plus Stage C `PostText` outside formed links—so `loose-end-paragraph`, `nested-cross-pairs`, `deferred-closers-single` `*a [` + `b* ` × `K`, and `deferred-closers-nested` `*a ` × `K` + `[ ` + `b* ` × `K` all run in strict `O(log B)` across BOF, midpoint, and EOF edits, `Z [x` ‖ `](u)` ‖ `](v)` -> `[Z [x](u)](v)` never nests links, `_a [*b_ c*`, `*x [a*b* c]`, `**x [*a**b* c*`, and `xa**b** c` -> `**xa**b** c` match CommonMark 0.31 / `oracle::baseline_parse` identically, `[a [b](c)] [d](e)` preserves `[d](e)` as `Link`, and ``[x](/a`b) *c* d` `` skips `(/a`b)` before visiting inner `` ` ``).
- [ ] Build `packages/markdown-core-rs/tests/piece_seams.rs` **before Stage 4 cutover**:
  - Property-test associativity `combine(combine(A, B), C) == combine(A, combine(B, C))` and identity laws across all summary monoids (`TickRunStats`, `RawUnescapedClose`, `AutolinkClose`, `[EscCloseStats; 2]`, `[RawDestStats; 2]`, `(popped_bras, pushed_bras)` + `BraFlow`, `(popped_delims, pushed_delims)` + `DelimFlow`, `RowCells`, `PeerTail`, `CloserMask`) including cross-seam split tokens (`--|>`, `-|->`, `?|>`, `]]|>`, `%|%`, `$|$`, `\|)`, `\` + `>`, `#` + `://`, and odd/even trailing backslash chains).
  - Run forced piece cuts at **every UTF-8 char boundary** (exhaustive 2-cut and 3-cut sweeps on adversarial seam cases: `_a [*b_ c*`, `_a [*b_ c*]`, `_a [*b_ c*](/url)`, `*x [a*b* c]`, `*x [a*b* c](/url)`, `**x [*a**b* c*`, `xa**b** c` -> `**xa**b** c`, `Z [x` ‖ `](u)` ‖ `](v)` with BOF `[` insert/delete, `[a [b](c)] [d](e)`, `[outer [a [b](c)]](u)`, `#a#b`, `#https://example.com`, `#https:/` -> `#https://x`, `#a/`, `#1·2`, `*a [b* c]`, `*a [b* c](/url)`, ``[x](/a`b) *c* d` ``, ``[a `]` b](/url)``, `<https://example.com/a\>`, BOF `*`/`[` insert/delete on `loose-end-paragraph`, `nested-cross-pairs`, `deferred-closers-single`, and `deferred-closers-nested`, cross-piece lazy prose, and cross-piece `FoldPrior`) plus seeded random `1..=32` B tiny-piece cuts over `SliceAhead` across all `4,199` fixtures and `676` upstream examples, asserting 100% AST, `Token`, and `MarkState` equivalence against unsplit parses and `oracle::baseline_parse`.

### Stage 4 — Atomic Production Cutover, `markdown-core-oracle` Isolation, Synchronized `A2.1` Diff Contract, and Hard Sublinear Gates

- [ ] Extract and freeze the pre-rewrite batch reference parser into a workspace test-only crate `packages/markdown-core-oracle` (`publish = false`, listed only under `[dev-dependencies]` of `packages/markdown-core-rs` and `fuzz`) so three-way differential testing (`incremental == fresh_open == markdown_core_oracle::baseline_parse`) is preserved while zero legacy code enters production builds.
- [ ] Cut `PieceRecord` (`512..=2048` B), `TileTree` (`impl SpanAhead`), `session/driver.rs`, and `session/read.rs` over to `Arc<[TapeRec]>` + `Arc<TapeAux>` + `PeerTail`:
  - Consolidate AST lowering and token/construct reading into one single-pass `TapeWalker` in `src/session/read.rs` (making `NodeHead` strictly ordinal-free by removing `NodeHead.offset` and keeping `Table` shell `columns` empty in `NodeHead.shell`, backed by on-demand `Snapshot::{cell_column_at, part_table_columns}` in `O(log B + part)`); delete `src/session/drive.rs` (`ScopeDriver`), `TileItem`, `OpenHead`, `CloseTail`, `TileNode`, `tree::clone_shifted`, `block_events`, `InlineData::sub_events`, `TileRecord::alone`, `Hull::bond` / `part`, and throwaway `chain_break` compiles.
  - Wire `DialectProfile::rules_in` (`src/session/profile.rs:352`) directly to the live `PhaseTable` so `tests/freeze.rs` guards live execution order.
- [ ] Upgrade `src/session/index.rs` in place: replace unbounded `OrderKey(Vec<u64>)` with fixed 16-byte `Copy` `OrderKey { head: i64, low: u64 }` (signed BOF/EOF `±ORDER_STEP` + Bender et al. ESA 2002 local tag-range re-spacing updating `PieceRecord`-owned entries directly) and replace flat `Vec`s in `DefSlot` with `crate::sum::SumTree` (`O(log c)` duplicate updates, zero cardinality branches; `G-PERF-1`).
- [ ] Synchronize `EditDiff` and its consumers (`G-PERF-2`, `G-PERF-3`, `G-PERF-5`):
  - Add `EditDiff::containers: Vec<ContainerDelta>`, remove `Cause::Container`, upgrade `TileDelta.touched` to `TileDelta::touched_parts: Box<[Bounds]>` (`<= 2` disjoint parts `[part_edit, part_trunc]` on bounded-cell `wide-table-body-pipe`, and output-sensitive `O(log B + |Δparts_cell|)` cell-host propagation when `|` severs or joins a multi-piece inline span inside a multi-piece cell as in `wide-cell-pipe-split`), delete `Finder::sweep`, and guard unclosed-to-EOF wakeups with complete post-edit line `CloserMask`.
  - Update `docs/architecture/editor-integration.md` (§4.1–§4.2), `packages/markdown-core-rs/tests/diffs/mod.rs` (`A2.1-Tile`, `A2.1-Container`, and `check_part` over `touched_parts`), `tests/checks/mod.rs`, `packages/markdown-core-lsp/src/ledger.rs`, and `MCB4` `status = 2` diff codecs + bindings (Rust, Swift, Kotlin, ES) in lockstep.
- [ ] Delete every superseded file and entry point from `packages/markdown-core-rs`:
  - Delete `src/parser.rs`, `src/oracle.rs`, `src/subtokenize.rs`, `src/resolve.rs`, `src/state.rs`, `src/choice.rs`, `src/tokenizer.rs`, `src/event.rs`, `src/ahead.rs`, `src/to_ast.rs`, `src/construct/*`, `src/session/drive.rs`, `markdown_core::events` (`src/lib.rs:43–72`), and the `--events` flag in `src/bin/markdown-core.rs` (retaining `src/dump.rs` and `markdown-core [--batch] FILE`).
  - Update `packages/markdown-core-rs/tests/modules.rs`, `scripts/tools/rust-recursion.json` (`pnpm check:rust-recursion`), and `MarkdownCoreWire.xcframework` (`pnpm build:swift-parser`) in lockstep.
- [ ] Remove `LISTED` and `PER_TILE = 1200` from `scripts/correctness/check-rust-sublinear.mjs`, remove the `G8` exception from `packages/markdown-core-lsp/tests/locality.rs`, activate all Stage 0 constant-output (`<= 1.5×` raw, including `SPREAD` max, `deferred-closers-single`, `deferred-closers-nested`, and BOF `*`/`[` edits on `loose-end-paragraph` & `nested-cross-pairs`) and cascading (`<= 1.5×` per changed piece/part + oracle-exact `diff.tiles.len()` / `touched_parts`, including `wide-cell-pipe-split`) Callgrind gates, and enforce `p95 <= 20%` across all local edit scenarios in `examples/bench_edits.rs`.

### Stage 5 — `L5` Consolidated Readers, Incremental `CursorContext` / `Slot` / `spell`, Rich-Command Planner, and Formatter

- [ ] Implement `Snapshot::tile_read_in` (`src/session/read.rs`) returning `TilePart { bounds, path, nodes, piece, tokens, constructs: Vec<WholeConstruct>, flags: Vec<TileFlag> }` in one pass (`G-LSP-6`), alongside `Snapshot::{cell_column_at, part_table_columns}`.
- [ ] Implement `Snapshot::resolve_dest` covering link references, footnotes (`G3`), heading anchors (`#slug` and explicit `{#id}`), standalone `#block-id#`, and `@specimen`.
- [ ] Implement `Snapshot::context_at(byte)` (`src/session/context.rs`, `O(log B + piece)`) and `Snapshot::spell_slot` across all 14+ `SlotKind`s via `SemanticHooks::{slots, spell}`.
- [ ] Implement `Snapshot::read_rich_delta`, `Snapshot::plan_command` (`src/session/command.rs`), and `Snapshot::format_markdown` (`src/session/format.rs`).
- [ ] Add `packages/markdown-core-rs/tests/element_audit.rs` (verifying built-in `ElementSpec` sync with `features.json`, `specs/profiles/*.txt`, and `canonical-ast.json`) and `tests/extensibility.rs` (proving single-struct embedder custom element registration).

### Stage 6 — `L7` Zero-I/O `LspEngine` and "LSP as Source of Command" (Source-of-Truth & Non-Monotonic Rich Formatting)

- [ ] Refactor `packages/markdown-core-lsp` around zero-I/O `LspEngine` (`src/engine.rs`) + thin stdio wrapper (`src/main.rs`, `src/transport.rs`), updating `packages/markdown-core-lsp/tests/surface.rs` allowlists in lockstep.
- [ ] Replace `Ledger::read` double piece reads and delete all four manual multi-part share stitchers (`facts::whole`, heuristic token-probing, `features::joins`/`link_bounds`, `features::label_at`) in favor of `Snapshot::tile_read_in`.
- [ ] Implement inbound rich-formatting projection (`src/rich.rs`) with `RichMarkState` and `CommandStability::{Provisional, BoundaryCommitted}` enums:
  - Emit `markdownCore/publishRichFormatting` (`patches` declarative view over Markdown source of truth + discrete `RichFormatCommand`s) and serve `markdownCore/richFormattingRange` + `textDocument/onTypeFormatting`.
- [ ] Implement outbound grammar-verified commands via `workspace/executeCommand` (`markdownCore.format.toggle`, `wrapLink`, `block.set`, `task.toggle`, `edit.enter`, `edit.indent`, `table.mutate`).
- [ ] Add `packages/markdown-core-lsp/tests/commands.rs` covering all 43 AST constructs, **non-monotonic typing sequences** (`**ABC*` -> `**ABC**`, `*(*foo*)*`, remote `[id]:` updates, fence toggles), and UTF-8 / UTF-16 / UTF-32 round-trip verification.

### Stage 7 — Full-Featured LSP 3.17 Intelligence, Refactoring, Formatting, and Seam-Exact Semantic Token Deltas

- [ ] Implement `textDocument/completion` and `completionItem/resolve` backed by `Snapshot::context_at` and `Snapshot::spell_slot`.
- [ ] Upgrade `definition`, `declaration`, `references`, `documentHighlight`, `prepareRename`, and `rename` across all 7 namespaces (`[ref]`, `[^footnote]`, `#heading-anchor` / `{#id}`, `#block-id#`, `[[CrossLink#Heading^block]]`, `[@cite]` / `(@specimen)`, `#topic`).
- [ ] Upgrade `documentLink` (`#anchor`, `[[CrossLink]]`), `hover`, `documentSymbol` (full outline), `workspace/symbol`, `callHierarchy`, pull/push diagnostics + `codeAction` quick fixes, `formatting` / `rangeFormatting`, `selectionRange`, `inlayHint`, `codeLens`, and `$/cancelRequest`.
- [ ] Replace whole-document `O(T log N)` re-encoding in `semanticTokens/full/delta` with `SumTree<PieceTokenSlice>` (`head_token`, `tail_token_rel`, piece-invariant `interior_u32s`, `non_empty_pieces` summary) re-encoding touched pieces plus `P_succ`'s 5-`u32` seam header across tokenless-piece edits and deletions in `O((1 + |intervals|) log N + changed_pieces)`.

### Stage 8 — Cross-Platform In-Process Command-LSP Packages (C ABI, Swift, Kotlin, ECMAScript)

- [ ] Expose `packages/markdown-core-lsp/include/markdown_core_lsp.h` (`markdown_core_lsp_{open, close, send, take_outbound, alloc, free}`) and link into native/WASM build artifacts.
- [ ] Ship in-process bindings: Swift `MarkdownCoreLSP`, Kotlin `com.nouprax.markdown.core.lsp`, and ECMAScript `@nouprax/es-markdown-core/lsp`.
- [ ] Update `scripts/audit/check-public-surface.sh`, `scripts/audit/check-package-contents.sh`, `scripts/release/check-version.mjs`, Kotlin `.api` / `jvm-visible-surface.txt` dumps, and `MarkdownCoreWire.xcframework` (`pnpm build:swift-parser`) in lockstep.

### Stage 9 — Final Section-by-Section Design Conformance and Legacy-Deletion Audit

- [ ] Audit every section (`§0`, `§1.1–1.3`, `§2.1–2.5`) of `docs/architecture/callback-kernel-and-command-lsp.md` line-by-line against the landed repository code.
- [ ] Run mechanical `git grep` and `tests/modules.rs` / `tests/surface.rs` checks proving every retired file, symbol, and gate exemption (`parser.rs`, `subtokenize.rs`, `resolve.rs`, `state.rs`, `choice.rs`, `tokenizer.rs`, `event.rs`, `ahead.rs`, `to_ast.rs`, `construct/`, `session/drive.rs`, `session/text.rs`, `session/sum.rs`, `ScopeDriver`, `TileItem`, `NodeHead::offset`, `Cause::Container`, `Hull`, `TileRecord::alone`, `lib::events`, `--events`, `Finder::sweep`, `LISTED`, `PER_TILE`, `facts::whole`, `features::joins`) has zero occurrences in active production crates.
- [ ] Run full cross-platform verification (`pnpm verify`, `pnpm test:rust`, `pnpm check:rust-linear`, `pnpm check:rust-sublinear`, `pnpm check:rust-recursion`, `pnpm test:es-node`, `pnpm test:es-browser`, Kotlin JVM/Android/Native tests, Swift macOS/iOS tests, and `scripts/audit/check-repository.sh --physical`).
- [ ] Publish an explicit item-by-item closure report enumerating every requirement, its verifying test/gate, and confirming zero unimplemented or deferred items remain.
