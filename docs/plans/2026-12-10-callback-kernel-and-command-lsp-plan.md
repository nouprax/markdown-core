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

### Stage 0 — Acyclic Tier Gate, Coordinate Closure (`G4–G6`), and Diagnostic Locality Harness

- [ ] Extend `packages/markdown-core-rs/src/session/text.rs` (`TextStats`, `SourceText`, `Unit`) with `Unit::Utf32` (`G4`), `SourceText::line_end(line)` (`G6`), and the 11-bit `CloserMask` (with 9-byte leaf-boundary prefix/suffix fusion for mid-line HTML closing tags `-->`, `?>`, `]]>`, `</script|pre|style|textarea>`), keeping all UTF-16 and UTF-32 code-unit arithmetic isolated to `session/text.rs`.
- [ ] Extend `scripts/tools/generate-features.mjs` to generate `Feature::name(&self) -> &'static str` and `Feature::from_name(name: &str) -> Option<Self>` from `docs/specs/features.json` (`G5`), removing `Debug`-string matching in `packages/markdown-core-lsp/src/server.rs`.
- [ ] Encode the 8-tier acyclic DAG (`L0 contract/ast` <- `L1 text` <- `L2 kernel` <- `L3 element` <- `L4 session::{profile, tree, scope, index, driver}` <- `L5 session::{read, context, command, format}` <- `L6 wire/ffi`) into `packages/markdown-core-rs/tests/modules.rs` `FORBIDDEN`:
  - Forbid `src/element/<a_rule>.rs` from importing any sibling `src/element/<b_rule>.rs` or `crate::session::*`.
  - Forbid `src/kernel/*` from importing `crate::element::*` or `crate::session::{profile, tree, scope, index, driver, read, context, command, format}`.
- [ ] Add the new adversarial shapes (`repeated-bof-insert`, `repeated-midpoint-insert`, `duplicate-def-winner-edit`, `fenced-info-edit`, `callout-header-edit`, `trailing-anchor-attach`, `wide-table-body-pipe` at `40,000` cells, `wide-table-col-count-change`, `long-dest-line`, `long-attr-line`, `long-wide-backtick-code`, `loose-end-paragraph`, `toggle-leading-backtick`, `toggle-leading-emphasis`, `unclosed-bof-fence-toggle`, `eof-append-under-unclosed`) to `packages/markdown-core-rs/tests/shapes/mod.rs`:
  - Run **immediate correctness and oracle equivalence** on all new shapes in `tests/edits.rs` (including dedicated `eof_edits_under_unclosed_openers` differential fuzzing), keeping Stage 0 100% CI-green.
  - Record diagnostic baseline instruction counts in `examples/sublinear.rs --report-pending` (including per-position maxima for `SPREAD`) **without** adding temporary exemptions; hard Callgrind enforcement activates in Stage 4 once the kernel and index cut over.
- [ ] Verify Stage 0 with `cargo test --workspace --locked` and `pnpm verify`.

### Stage 1 — `L0` Vocabulary, `L2` Callback Kernel, Zero-Copy `RopeCursor`, and Exact 16-Byte `TapeRec` (Test-Isolated)

- [ ] Create `packages/markdown-core-rs/src/contract.rs` (`L0`) defining `RuleId`, `Phase`, `MarkRole`, `MarkState`, `DefKey`, `DefRecord`, `Miss`, `#[repr(C)] ElemState` (`assert!(size_of::<ElemState>() == 16)`), and `#[repr(C)] TapeRec` (`assert!(size_of::<TapeRec>() == 16)`), obeying `tests/names.rs` (`g`/`j`/`y`-free identifiers).
- [ ] Implement `RopeCursor<'a>` in `packages/markdown-core-rs/src/session/text.rs` (`L1`) reading directly across `512..=2048`-byte `Arc<TextLeaf>` slices plus `O(log N)` `LineScan`, `RowScan`, and `CloserMask` queries.
- [ ] Create `packages/markdown-core-rs/src/kernel/{mod.rs, probe.rs, table.rs, pair.rs, run.rs}` (`L2`, gated under `#[cfg(test)]` until Stage 4 cutover so production runs only one engine at a time):
  - `ElementSpec`, `ByteMask`, `FlowKind`, `BlockProbe`, `ProbeOutcome` (`Claim`, general `FoldPrior`, `Miss`—zero construct-specific `RecastProse`/`AttachMeta` or `can_interrupt_paragraph: bool`), `ContOutcome`, `InlineProbe`, `InlineOutcome`, `PairArena`, `BarrenCache`, and the 2-step lazy-continuation protocol in `Kernel::step_line`.
  - Live 256-byte `PhaseTable` compiled from active `ElementSpec`s and topological `before`/`after` constraints.
- [ ] Add unit and property tests verifying that reordering or disabling any `RuleId` immediately governs `PhaseTable` dispatch, and that `TapeRec` leaf records partition `[0, piece_len)` without gaps.

### Stage 2 — Port All Container and Block Elements to Isolated `src/element/*.rs` Callbacks + `block_skeleton` Harness

- [ ] Implement isolated `ElementSpec` modules (`L3`, `#[cfg(test)]` until Stage 4) for the five containers under `packages/markdown-core-rs/src/element/`:
  - `quote.rs`, `list_item.rs` (+ `task_check.rs`), `footnote_def.rs`, `directive_box.rs`, and `def_body.rs` using `BlockHooks::{open, cont}` on `RopeCursor` with zero scratch child `Tokenizer` allocations (`G-PERF-6`).
- [ ] Implement isolated `ElementSpec` modules for all block/flow leaves and `FoldPrior` transforms:
  - `blank_line.rs`, `frontmatter.rs`, `code_indented.rs`, `callout.rs`, `raw_fence.rs`, `formula.rs` (block mode), `html_flow.rs`, `heading_atx.rs`, `heading_setext.rs` (`ProbeOutcome::FoldPrior`), `thematic_break.rs`, `directive_leaf.rs`, `comment.rs` (block mode), `block_id.rs` (`ProbeOutcome::FoldPrior`), `def_term.rs`, `table.rs`, `reference_def.rs`, and `paragraph.rs`.
- [ ] Build `packages/markdown-core-rs/tests/block_skeleton.rs` (strip inline children of every `InlineHost` to exact host byte slice lists `Vec<Bounds>` plus container/leaf `Kind` shells, attributes, anchors, list `tight`, fence `closed`, and `DefRecord`s) and verify 100% block-skeleton equivalence between `kernel` and `oracle::baseline_parse` across all `4,199` shared fixtures and `676` upstream examples under both `Base::Core` and `Base::CommonMark`.

### Stage 3 — Port All Inline Elements, Exact Seam-Fusing Closer Monoids, and Two-Stage Pairing

- [ ] Implement isolated `ElementSpec` modules for all inline atoms, delimiters, and bracket constructs under `packages/markdown-core-rs/src/element/`:
  - Atoms: `escape.rs`, `char_ref.rs`, `hard_break.rs`, `raw_inline.rs`, `autolink.rs`, `autolink_literal.rs`, `html_inline.rs`, `formula.rs` (inline mode), `comment.rs` (inline mode), `cross_link.rs`, `directive_inline.rs`, `topic.rs`, `attributes.rs`.
  - Paired delimiters & brackets: `attention.rs` (`*`, `_`, `~~`, `~`, `^`, `==`, `++` honoring `Feature::LooseFlanks`) and `bracket.rs` + `citation.rs` (`[`, `![`, `[^`, `^[`, `[...]{.attrs}`, `[@cite]`).
- [ ] Implement the mode-specific seam-fusing closer monoids in `src/session/scope.rs` (`G-PERF-4`):
  - `TickRunStats` separating boundary `lead_ticks`/`tail_ticks`/`all_ticks` from strictly interior `inner_small: u64` (`1..=64`) and `inner_max_large: u32` (`> 64`, backed by `LargeTickIndex`) so boundary fragments never pollute OR bitmaps.
  - `RawUnescapedClose` (seam fusion for `-->`, `?>`, `]]>`, `%%`), `[EscCloseStats; 2]` (indexed by `entry_escaped: bool` for `$`/`$$`/`\)`, link titles, attributes, autolinks), and `[RawDestStats; 2]` (enforcing `RESOURCE_DESTINATION_BALANCE_MAX = 32` from `util/constant.rs:235`).
- [ ] Wire the two-stage inline runner (Stage A opaque atom veiling + Stage B single-pass bracket stack with link-inside-link deactivation, `O(log P)` `RawDestStats`/`TitleCloseStats` suffix probe, reference fallback, and bracket-scoped emphasis).
- [ ] Verify full three-way AST equivalence (`kernel` == `oracle::baseline_parse`), lossless `Token` partitions, and `specs/editor/mark-states.json` prefix tables across all `4,199` fixtures, `676` upstream examples, and seeded fuzzers.

### Stage 4 — Atomic Production Cutover, `markdown-core-oracle` Isolation, Complete Legacy Deletion, and Hard Sublinear Gates

- [ ] Extract and freeze the pre-rewrite batch reference parser into a workspace test-only crate `packages/markdown-core-oracle` (`publish = false`, listed only under `[dev-dependencies]` of `packages/markdown-core-rs` and `fuzz`) so three-way differential testing (`incremental == fresh_open == markdown_core_oracle::baseline_parse`) is preserved while zero legacy code enters production builds.
- [ ] Cut `PieceRecord` (`512..=2048` B), `session/driver.rs`, and `session/read.rs` over to `Arc<[TapeRec]>` + `Arc<TapeAux>`:
  - Consolidate AST lowering and token/construct reading into one single-pass `TapeWalker` in `src/session/read.rs`; delete `src/session/drive.rs` (`ScopeDriver`), `TileItem`, `OpenHead`, `CloseTail`, `TileNode`, `tree::clone_shifted`, `block_events`, `InlineData::sub_events`, `TileRecord::alone`, `Hull::bond` / `part`, and throwaway `chain_break` compiles.
  - Wire `DialectProfile::rules_in` (`src/session/profile.rs:352`) directly to the live `PhaseTable` so `tests/freeze.rs` guards live execution order.
- [ ] Upgrade `src/session/index.rs` in place: replace unbounded `OrderKey(Vec<u64>)` with fixed 16-byte `Copy` `OrderKey { head: i64, low: u64 }` (signed BOF/EOF `±ORDER_STEP` + Bender et al. ESA 2002 local tag-range re-spacing updating `PieceRecord`-owned entries directly) and replace flat `Vec`s in `DefSlot` with `session::sum::SumTree` (`O(log c)` duplicate updates, zero cardinality branches; `G-PERF-1`).
- [ ] Add `EditDiff::containers: Vec<ContainerDelta>` (`src/session/mod.rs`), delete `Finder::sweep`, update `PieceStats` cell-count monoid (`G-PERF-2`, `G-PERF-3`), guard unclosed-to-EOF wakeups with complete post-edit line `CloserMask` (`G-PERF-5`), and update `MCB4` `status = 2` diff codecs in Rust, Swift, Kotlin, and ES in lockstep.
- [ ] Delete every superseded file and entry point from `packages/markdown-core-rs`:
  - Delete `src/parser.rs`, `src/oracle.rs`, `src/subtokenize.rs`, `src/resolve.rs`, `src/state.rs`, `src/choice.rs`, `src/tokenizer.rs`, `src/event.rs`, `src/ahead.rs`, `src/to_ast.rs`, `src/construct/*`, `src/session/drive.rs`, `markdown_core::events` (`src/lib.rs:43–72`), and the `--events` flag in `src/bin/markdown-core.rs` (retaining `src/dump.rs` and `markdown-core [--batch] FILE`).
  - Update `packages/markdown-core-rs/tests/modules.rs`, `scripts/tools/rust-recursion.json` (`pnpm check:rust-recursion`), and `MarkdownCoreWire.xcframework` (`pnpm build:swift-parser`) in lockstep.
- [ ] Remove `LISTED` and `PER_TILE = 1200` from `scripts/correctness/check-rust-sublinear.mjs`, remove the `G8` exception from `packages/markdown-core-lsp/tests/locality.rs`, activate all Stage 0 constant-output (`<= 1.5×` raw, including `SPREAD` max) and cascading (`<= 1.5×` per changed piece + oracle-exact `diff.tiles.len()`) Callgrind gates, and enforce `p95 <= 20%` across all local edit scenarios in `examples/bench_edits.rs`.

### Stage 5 — `L5` Consolidated Readers, Incremental `CursorContext` / `Slot` / `spell`, Rich-Command Planner, and Formatter

- [ ] Implement `Snapshot::tile_read_in` (`src/session/read.rs`) returning `TilePart { bounds, path, nodes, piece, tokens, constructs: Vec<WholeConstruct>, flags: Vec<TileFlag> }` in one pass (`G-LSP-6`).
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
- [ ] Run mechanical `git grep` and `tests/modules.rs` / `tests/surface.rs` checks proving every retired file, symbol, and gate exemption (`parser.rs`, `subtokenize.rs`, `resolve.rs`, `state.rs`, `choice.rs`, `tokenizer.rs`, `event.rs`, `ahead.rs`, `to_ast.rs`, `construct/`, `session/drive.rs`, `ScopeDriver`, `TileItem`, `Hull`, `TileRecord::alone`, `lib::events`, `--events`, `Finder::sweep`, `LISTED`, `PER_TILE`, `facts::whole`, `features::joins`) has zero occurrences in active production crates.
- [ ] Run full cross-platform verification (`pnpm verify`, `pnpm test:rust`, `pnpm check:rust-linear`, `pnpm check:rust-sublinear`, `pnpm check:rust-recursion`, `pnpm test:es-node`, `pnpm test:es-browser`, Kotlin JVM/Android/Native tests, Swift macOS/iOS tests, and `scripts/audit/check-repository.sh --physical`).
- [ ] Publish an explicit item-by-item closure report enumerating every requirement, its verifying test/gate, and confirming zero unimplemented or deferred items remain.
