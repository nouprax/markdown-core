# Callback Kernel, Sublinear Local Editing, and Command-LSP Landing Plan

This execution plan lands the target architecture and code-level blueprint
defined in
[`docs/architecture/callback-kernel-and-command-lsp.md`](../architecture/callback-kernel-and-command-lsp.md)
across `packages/markdown-core-rs`, `packages/markdown-core-lsp`, and the Swift,
Kotlin, and ECMAScript bindings.

Every stage below is a self-contained, CI-green pull request slice. Legacy and
parallel mechanisms are deleted completely at cutover (Stage 4 and Stage 6),
leaving one callback-driven parsing kernel, one relative tape representation,
zero sublinear gate exemptions, and one cross-platform Command-LSP engine.

---

## Stage Checklist

### Stage 0 — Boundary Gates, Coordinate Closure (`G4–G6`), and Adversarial Locality Harness

- [ ] Extend `packages/markdown-core-rs/src/session/text.rs` (`TextStats`, `SourceText`, `Unit`) with `Unit::Utf32` (`G4`) and `SourceText::line_end(line)` (`G6`), keeping all UTF-16 and UTF-32 code-unit arithmetic isolated to `session/text.rs` (`tests/modules.rs`).
- [ ] Extend `scripts/tools/generate-features.mjs` to generate `Feature::name(&self) -> &'static str` and `Feature::from_name(name: &str) -> Option<Self>` from `docs/specs/features.json` (`G5`), removing `Debug`-string matching in `packages/markdown-core-lsp/src/server.rs`.
- [ ] Extend `packages/markdown-core-rs/tests/modules.rs` with mechanical import-boundary rules for `src/kernel/*` and `src/element/*`:
  - Forbid any `src/element/<a_rule>.rs` from importing another `src/element/<b_rule>.rs`.
  - Forbid `src/kernel/*` from importing concrete `src/element/<rule>` modules (all dispatch must flow through `ElementSpec` tables).
- [ ] Expand `packages/markdown-core-rs/tests/shapes/mod.rs` and `examples/sublinear.rs` with the missing front, middle, and tail adversarial shapes (`repeated-bof-insert`, `repeated-midpoint-insert`, `duplicate-def-winner-edit`, `fenced-info-edit`, `callout-header-edit`, `trailing-anchor-attach`, `wide-table-head-pipe`, `wide-table-body-pipe` at `40,000` cells, `long-dest-line`, `long-attr-line`, `long-wide-backtick-code`, `loose-end-paragraph`, `eof-append-under-unclosed`) and record per-position maxima for `SPREAD` shapes alongside sums.
- [ ] Verify Stage 0 with `cargo test --workspace --locked` and `pnpm verify`.

### Stage 1 — `L1` Callback Kernel, Zero-Copy `RopeCursor`, Single `Tape`, and Live `PhaseTable`

- [ ] Create `packages/markdown-core-rs/src/kernel/{mod.rs, cursor.rs, tape.rs, table.rs, pair.rs, run.rs}` obeying `tests/names.rs` (`g`/`j`/`y`-free identifiers) and `tests/modules.rs` (zero interior mutability):
  - `RopeCursor<'a>`: direct zero-copy scanning across `Arc<TextLeaf>` slices (`512..=1024` B) plus `O(log N)` `LineScan` and `RowScan` summary queries.
  - `TapeRec` (`16` bytes, `Copy`), `RecSort` (`Enter`, `Exit`, `Leaf`), `LeafSort` (`Content`, `Delimiter`, `Prefix`, `Space`, `Literal`), and `ElemState` (`16` bytes, `Copy`).
  - `BarrenCache` keyed by `(RuleId, rel_offset)` storing `Miss::{Exhausted, Refused}` for linear negative-lookahead memoization.
  - `PairArena`: generic delimiter-run and bracket candidate stack invoking `InlineHooks::pair`.
- [ ] Create `packages/markdown-core-rs/src/element/{mod.rs, spec.rs}` defining `ElementSpec`, `ByteMask`, `FlowKind`, `BlockHooks` (`open`, `cont`, `settle`), `InlineHooks` (`scan`, `pair`), and `SemanticHooks` (`lower`, `slots`, `spell`, `command`).
- [ ] Wire `DialectProfile` (`src/session/profile.rs`) to compile enabled `ElementSpec`s and topological `before`/`after` constraints into a live 256-byte `PhaseTable` executed directly by `kernel::run`, eliminating dead `ordered_per_phase` drift (`G-ARCH-3`).
- [ ] Add unit and property tests verifying that reordering or disabling any `RuleId` in `ProfileBuilder` immediately governs kernel dispatch, and that `RecSort::Leaf` records partition `[0, piece_len)` without gaps.

### Stage 2 — Port All Container and Block Elements to Isolated `src/element/*.rs` Callbacks

- [ ] Implement isolated `ElementSpec` modules for the five container constructs under `packages/markdown-core-rs/src/element/`:
  - `quote.rs` (`BlockQuote`), `list_item.rs` (`ListItem` + `task_check.rs`), `footnote_def.rs` (`FootnoteDefinition`), `directive_box.rs` (`DirectiveContainer`), and `def_body.rs` (`DefinitionBody`), using `BlockHooks::{open, cont}` directly on `RopeCursor` with zero scratch child `Tokenizer` allocations (`G-PERF-6`).
- [ ] Implement isolated `ElementSpec` modules for all block/flow leaves and recasting constructs:
  - `blank_line.rs`, `frontmatter.rs`, `code_indented.rs`, `callout.rs`, `raw_fence.rs`, `formula.rs` (block mode), `html_flow.rs`, `heading_atx.rs`, `heading_setext.rs` (`SettleOutcome::RecastProse`), `thematic_break.rs`, `directive_leaf.rs`, `comment.rs` (block mode), `block_id.rs` (`SettleOutcome::AttachMeta`), `def_term.rs`, `table.rs` (`FlowKind::TableRows`), `reference_def.rs`, and `paragraph.rs`.
- [ ] Implement `SemanticHooks::lower` on each block `ElementSpec` to construct canonical `ast::Kind` shells directly from `(ElemState, TapeAux, children)` without `Event` or `TileItem` intermediates.
- [ ] Verify block-level equivalence across all `4,199` shared fixtures and `676` upstream examples under both `Base::Core` and `Base::CommonMark`.

### Stage 3 — Port All Inline Elements to `InlineHooks`, Parameterized Span Summaries, and `O(d + log K)` Tree Pairing

- [ ] Implement isolated `ElementSpec` modules for all inline atoms, delimiters, and bracket constructs under `packages/markdown-core-rs/src/element/`:
  - Atoms: `escape.rs`, `char_ref.rs`, `hard_break.rs`, `raw_inline.rs`, `autolink.rs`, `autolink_literal.rs`, `html_inline.rs`, `formula.rs` (inline mode), `comment.rs` (inline mode), `cross_link.rs`, `directive_inline.rs`, `topic.rs`, `attributes.rs`.
  - Paired delimiters & brackets: `attention.rs` (`*`, `_`, `~~`, `~`, `^`, `==`, `++` via `InlineHooks::pair` honoring `Feature::LooseFlanks`) and `bracket.rs` + `citation.rs` (`[`, `![`, `[^`, `^[`, `[...]{.attrs}`, `[@cite]` via `InlineHooks::pair` + `CiteScan` monoid).
- [ ] Implement parameterized multi-piece closer-location monoids and two-view `(normal_view, veiled_view)` projection in `TileStats` (`G-PERF-4`): boundary backtick fusion + `ticks_1_to_64: u64` + sparse `LargeTickIndex` for unrestricted `usize` code span lengths, `RawDestScan` parenthesis-balance monoid (`LINK_DESTINATION_BALANCE_MAX = 32`), and `StopByteMask` for titles, attributes, autolinks, formulas, comments, and HTML.
- [ ] Replace iterative multi-line `couple` (`O(K^2)` worst case) with `O(d + log K)` tree-guided monoid pairing over `TileTree` (`BracketBalance` and `DelimiterSummary`), re-evaluating only pieces whose boundary pairing verdict changed.
- [ ] Verify byte-identical canonical AST, lossless `Token` partitions, and `specs/editor/mark-states.json` prefix tables across all `4,199` fixtures and seeded edit fuzzers.

### Stage 4 — Kernel Cutover, Legacy Deletion, `OrderStamp` / `CandidateTree`, `ContainerDelta`, and Zero-Exemption Sublinear Gates

- [ ] Cut `PieceRecord` (`src/session/tree.rs`) and `session/driver.rs` over to `Arc<[TapeRec]>` + `Arc<TapeAux>` exclusively:
  - Delete `block_events`, `InlineData::sub_events`, `rel_items: Arc<Vec<TileItem>>`, `TileRecord::alone`, `Hull::bond` / `part`, and throwaway `chain_break` compilations (`G-ARCH-1`, `G-ARCH-2`).
- [ ] Replace `OrderKey(Vec<u64>)` and flat `DefSlot::{candidates, dependents}: Vec<...>` in `src/session/index.rs` with two-level fixed-size `OrderStamp { bucket: BucketId, local_tag: u64 }`, de-amortized `BucketTags: PersistentRadixVec<u128>`, and order-aware persistent balanced `CandidateTree` (`O(log B)` worst-case insert/remove/winner selection even for `c = Θ(B)` duplicate labels, with zero single-candidate cardinality branches; `G-PERF-1`).
- [ ] Add `EditDiff::containers: Vec<ContainerDelta>` (`src/session/mod.rs`), delete `Finder::sweep` (`O(B_container)`), remove `columns` from body-row `FlowState` checkpoints, move cell offsets to the `PieceStats` cell-count monoid (`G-PERF-2`, `G-PERF-3`), and guard unclosed-to-EOF reach with `eof_closer_mask: LineMask` (`G-PERF-5`).
- [ ] Update the `MCB4` `status = 2` diff wire codec (`src/wire.rs`, `docs/architecture/wire-format.md`) and the three platform diff decoders (`packages/swift-markdown-core`, `packages/kotlin-markdown-core`, `packages/es-markdown-core`) in lockstep to carry `containers: [ContainerDelta]`.
- [ ] Delete all superseded legacy files and symbols:
  - Remove `src/parser.rs`, `src/oracle.rs`, `src/subtokenize.rs`, `src/resolve.rs`, `src/state.rs`, `src/choice.rs`, `src/tokenizer.rs`, `src/event.rs`, `src/to_ast.rs`, and `src/construct/*` (replaced by `src/kernel/*` and `src/element/*`).
  - Update `packages/markdown-core-rs/tests/{modules.rs, freeze.rs}` and `scripts/tools/rust-recursion.json` (`pnpm check:rust-recursion`) in lockstep so zero stale call-graph entries remain.
  - Rebuild `packages/swift-markdown-core/MarkdownCoreWire.xcframework` via `pnpm build:swift-parser`.
- [ ] Remove `LISTED` and `PER_TILE = 1200` from `scripts/correctness/check-rust-sublinear.mjs`, remove the `G8` exception from `packages/markdown-core-lsp/tests/locality.rs`, and enforce `p95 <= 20%` across all local edit scenarios in `examples/bench_edits.rs`.
- [ ] Pass `pnpm check:rust-linear`, `pnpm check:rust-sublinear`, `pnpm check:rust-recursion`, `pnpm test:rust`, binding test suites, and `pnpm verify`.

### Stage 5 — `L4` Consolidated Readers, Incremental `CursorContext` / `Slot` / `spell`, Rich-Command Planner, and Formatter

- [ ] Implement `Snapshot::tile_read_in` (`src/session/read.rs`) returning `TilePart { bounds, path, nodes, piece, tokens, constructs: Vec<WholeConstruct>, flags: Vec<TileFlag> }` in one single walk over `TapeRec` + `TileTree` summaries (`G-LSP-6`).
- [ ] Implement `Snapshot::resolve_dest` covering link references, footnotes (`G3`), heading anchors (`#slug` and explicit `{#id}`), standalone `#block-id#`, and `@specimen` declarations.
- [ ] Implement `Snapshot::context_at(byte)` (`src/session/context.rs`, `O(log B + piece)` directly from `TapeRec` open constructs and `MarkState::Unclosed` delimiters) and `Snapshot::spell_slot` across all 14+ schema `SlotKind`s by implementing `SemanticHooks::{slots, spell}` on each owning `src/element/*.rs` module.
- [ ] Implement `Snapshot::read_rich_delta` and `Snapshot::plan_command` (`src/session/command.rs`) via `SemanticHooks::command` across all inline and block elements, plus `Snapshot::format_markdown` (`src/session/format.rs`, AST-equivalence-verified canonical writer).
- [ ] Add `packages/markdown-core-rs/tests/extensibility.rs` proving that registering a synthetic third-party `ElementSpec` into `ProfileBuilder` enables incremental parsing, `WholeConstruct` projection, completion slots, spelling, and rich commands with zero edits to kernel or session code.

### Stage 6 — `L6` Zero-I/O `LspEngine` and "LSP as Source of Command" (Bidirectional Rich Formatting)

- [ ] Refactor `packages/markdown-core-lsp` around a zero-I/O `LspEngine` (`src/engine.rs`) + thin stdio JSON-RPC wrapper (`src/main.rs`, `src/transport.rs`), updating `packages/markdown-core-lsp/tests/surface.rs` allowlists in lockstep for the new `markdown_core::session` L4 reader types.
- [ ] Replace `Ledger::read` double piece reads and delete all four manual multi-part share stitchers (`facts::whole`, heuristic token-probing, `features::joins`/`link_bounds`, `features::label_at`) in favor of `Snapshot::tile_read_in` (`WholeConstruct` + core heading metadata + `TileFlag`s).
- [ ] Implement inbound syntax-to-rich-text command projection (`src/rich.rs`):
  - Emit `markdownCore/publishRichFormatting` on `didChange` (when negotiated) and serve `markdownCore/richFormattingRange` pull requests, delivering nested `RichPatch` trees (`fullRange`, `contentRange`, `openDelimiter`, `closeDelimiter`, `markState`, `displayText`, `props`) and discrete `RichFormatCommand` events (`ApplyInlineFormat` e.g. `*ABC*` -> `Emphasis("ABC")` with `stripDelimiterEdits`, `ApplyBlockFormat`, `RevertFormat`).
  - Wire `textDocument/onTypeFormatting` for `\n` (`Enter` continuation/breakout) and closing syntax delimiters.
- [ ] Implement outbound grammar-verified rich-editor commands via `workspace/executeCommand`:
  - `markdownCore.format.toggle`, `markdownCore.format.wrapLink`, `markdownCore.block.set`, `markdownCore.task.toggle`, `markdownCore.edit.enter`, `markdownCore.edit.indent`, and `markdownCore.table.mutate`.
- [ ] Add `packages/markdown-core-lsp/tests/commands.rs` verifying keystroke-by-keystroke inbound formatting commands across all 43 AST constructs and round-trip AST verification for every outbound `executeCommand` across UTF-8, UTF-16, and UTF-32 sessions.

### Stage 7 — Full-Featured LSP 3.17 Intelligence, Refactoring, Formatting, and Seam-Exact `O(changed)` Semantic Token Deltas

- [ ] Implement `textDocument/completion` and `completionItem/resolve` backed by `Snapshot::context_at` and `Snapshot::spell_slot` for in-document symbols, frontmatter schema fields/values, callout variants, fenced code languages, host-supplied workspace files/headings/anchors/topics (`markdownCore/didIndexWorkspaceFiles`), and bibliography entries.
- [ ] Upgrade `definition`, `declaration`, `references`, `documentHighlight`, `prepareRename`, and `rename` to cover all 7 linkable namespaces (`[ref]`, `[^footnote]`, `#heading-anchor` / `{#id}`, `#block-id#`, `[[CrossLink#Heading^block]]`, `[@cite]` / `(@specimen)`, `#topic`) with `spell_slot` grammar verification on rename.
- [ ] Upgrade `documentLink` (supporting `#anchor` and `[[CrossLink]]`), `hover` (previews for footnotes, `#anchor` sections, references, citations, callouts, formulas), `documentSymbol` (full structural outline), `workspace/symbol`, and `callHierarchy` (`prepareCallHierarchy`, `incomingCalls`, `outgoingCalls`).
- [ ] Implement `textDocument/diagnostic` (pull) alongside `publishDiagnostics` (push) for all diagnostic codes (`unresolved-reference`, `unresolved-footnote`, `broken-anchor`, `duplicate-id`, `unused-definition`, `unclosed-fence`, `unclosed-delimiter`, `unmatched-delimiter`) plus `textDocument/codeAction` quick fixes and structural refactorings.
- [ ] Implement `textDocument/formatting`, `textDocument/rangeFormatting`, `textDocument/selectionRange`, `textDocument/inlayHint`, `textDocument/codeLens`, and `$/cancelRequest`.
- [ ] Replace whole-document `O(T log N)` re-encoding in `semanticTokens/full/delta` with an order-aware `SumTree<PieceTokenSlice>` (`head_token`, `tail_token_rel`, piece-invariant `interior_u32s`, and `non_empty_pieces` summary) that re-encodes touched pieces plus the first untouched successor non-empty piece's 5-`u32` seam header across tokenless-piece edits and deletions in `O((1 + |intervals|) log N + changed_pieces)`, mapping onto the standard LSP 3.17 `SemanticTokenTypes` legend.

### Stage 8 — Cross-Platform In-Process Command-LSP Packages (C ABI, Swift, Kotlin, ECMAScript)

- [ ] Expose the 6-function zero-I/O C ABI (`packages/markdown-core-lsp/include/markdown_core_lsp.h`: `markdown_core_lsp_open`, `close`, `send`, `take_outbound`, `alloc`, `free`) and link into the shared native/WASM artifacts.
- [ ] Ship idiomatic in-process Command-LSP bindings on all three target platforms:
  - Swift (`Package.swift` / `Package.release.swift`): `MarkdownCoreLSP` target/product exposing `LSPServer` and typed `RichFormatCommand` / `RichSpanNode` / `WorkspaceEdit` models (`Sendable`, concurrent `Snapshot` read support).
  - Kotlin Multiplatform (`packages/kotlin-markdown-core`): `com.nouprax.markdown.core.lsp.LspServer` across Android API 24+, JVM 17+, macOS arm64, and Linux x64 (updating `api/jvm`, `api/android`, `api/kotlin-markdown-core.klib.api`, and `specs/kotlin/jvm-visible-surface.txt`).
  - ECMAScript & TypeScript (`packages/es-markdown-core`): `@nouprax/es-markdown-core/lsp` subpath export for Node.js 20+ and browser WebAssembly workers.
- [ ] Update repository surface and packaging audits in lockstep:
  - `scripts/audit/check-public-surface.sh` (C ABI symbol table, Swift product inventory, Kotlin API dumps, ES `package.json` `exports`).
  - `scripts/audit/check-package-contents.sh`, `scripts/release/check-version.mjs`, and `scripts/build/create-swift-parser.sh` (`pnpm build:swift-parser`).
- [ ] Execute final end-to-end verification across all platforms: `pnpm verify`, `pnpm test:rust`, `pnpm check:rust-linear`, `pnpm check:rust-sublinear`, `pnpm check:rust-recursion`, `pnpm test:es-node`, `pnpm test:es-browser`, Kotlin JVM/Android/Native tests, Swift macOS/iOS tests, and `scripts/audit/check-repository.sh --clean`.
