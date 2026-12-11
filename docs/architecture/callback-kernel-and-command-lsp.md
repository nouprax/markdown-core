# Unified Callback Kernel, Sublinear Local Editing, and Command-Source LSP Architecture

Status: proposed design and code-level blueprint.
Supersedes the internal multi-pass dispatch and dual-lowering mechanics of
[the incremental engine](incremental-engine.md), closes the open locality and
interface gaps of [editor integration](editor-integration.md) and
[the language server](language-server.md), and revives the cross-platform
completion and rich-editing command goals of
[`2026-10-23-lsp-completion-engine.md`](../plans/2026-10-23-lsp-completion-engine.md)
on top of a single Rust callback kernel. The
[canonical AST contract](../specs/canonical-ast.md) (`43` node kinds) remains
100% preserved.

For the dependency-ordered execution stages, file migration checklist, and
final conformance audit, see
[`docs/plans/2026-12-10-callback-kernel-and-command-lsp-plan.md`](../plans/2026-12-10-callback-kernel-and-command-lsp-plan.md).

---

## 0. Architectural Axioms

Every design decision in this document is governed by six non-negotiable axioms:

1. **Core as Sole Scheduler and Sole Event Source**: The core kernel owns the
   input cursor, phase dispatch loop, lazy-continuation protocol, checkpoint
   state, negative-lookahead memoization arena, and tape writer. Syntax elements
   never call other syntax elements, never hold or mutate a tokenizer, never
   allocate child tokenizers, and never splice event vectors.
2. **Callback-Only Core–Element Boundary**: Every Markdown construct (container,
   block leaf, definition, inline atom, delimiter family, bracket construct) is
   an isolated `ElementSpec` under `src/element/` communicating with the kernel
   exclusively through pure, typed callback hooks (`open`, `cont`, `scan`,
   `pair`, `lower`, `slots`, `spell`, `command`). Adding an embedder-local
   custom rule lowering to existing `ast::Kind`s touches only its `ElementSpec`;
   adding a new canonical dialect construct never modifies kernel control flow,
   cursor mechanics, tree summaries, or LSP engine control flow (touching only
   its `ElementSpec` plus the schema-generated AST/wire/feature contracts;
   §2.2.4).
3. **Zero Dual Production Mechanisms and Zero Stacked State Machines**: One
   semantic operation has one data model and one general algorithm in production
   source. Legacy `lib::events` (`parser::parse`), multi-pass `EditMap` event
   splicing (`subtokenize`, `resolve::Name`), dual AST compilers
   (`to_ast::Compiler` alongside `to_ast::compile_tile_items`), `ScopeDriver`'s
   second `TileItem` state machine, physical multi-line tile bonding (`Hull` /
   `TileRecord::alone`), and quadruple retention (`block_events` + `sub_events`
   + `rel_items` + `alone`) are removed from `packages/markdown-core-rs`, while
   the independent differential reference parser is frozen in a dev-only test
   crate `packages/markdown-core-oracle` (`[dev-dependencies]`; §2.5.1).
4. **Strictly Acyclic Ownership DAG**: Each state layer has a single writer and
   strictly downward imports (`L0 Contract/AST <- L1 Text <- L2 Kernel <- L3
   Elements <- L4 Session State <- L5 Readers & Planners <- {L6 Wire/FFI, L7
   Command-LSP Engine}`). Shared vocabulary lives in `L0` and callback traits in
   `L2`, so `L2 Kernel` never imports `L3 Elements` or `L4 Session`, and `L3
   Elements` never imports `L4`/`L5`.
5. **Unexempted Output-Sensitive Sublinear Local Edits (Start, Middle, End)**:
   Every edit executes in `O(log B + |Δpieces|)` work, where `|Δpieces|` is the
   exact number of `512..=2048`-byte pieces whose own entry state, tokens, or
   AST nodes semantically changed. Constant-output local edits (`|Δpieces| =
   O(1)`—including BOF/middle/EOF typing, container header/attribute edits, list
   tight/loose flips, table column-alignment flips, duplicate-definition winner
   edits, and veiled interior span edits) run in **`O(log B)`** with **zero**
   `LISTED` / `PER_TILE` exemptions in `check-rust-sublinear.mjs`; genuinely
   cascading edits (`|Δpieces| = Θ(K)`, such as `toggle-leading-backtick` or
   unclosed fence toggles) are gated on bounded instructions per changed piece
   and oracle-exact diff tightness.
6. **Parse Result Drives Full-Featured LSP and LSP as Source of Command**:
   Markdown source text in a zero-I/O `LspEngine` (reachable in-process via
   C ABI / Swift / Kotlin / WASM and over stdio JSON-RPC) is the single source
   of truth, projecting full LSP 3.17 intelligence and bidirectional rich-text
   formatting directives directly from `(Snapshot, EditDiff)` without a second
   grammar, regex, or heuristic scanner.

---

## Part I — Complete Functional and Mechanism Gap Audit (`HEAD`)

Auditing `packages/markdown-core-rs`, `packages/markdown-core-lsp`, bindings,
and CI gates at `HEAD` (`91c05a3a`) reveals **18 concrete architectural,
algorithmic, and functional gaps** grouped into three categories.

### 1.1 Architecture, Ownership, and State-Machine Gaps (`G-ARCH`)

| ID | Defect | Exact Code Evidence (`packages/markdown-core-rs/src/`) | Architectural Violation |
| --- | --- | --- | --- |
| `G-ARCH-1` | **Dual compilers, duplicated subtokenizers, and legacy event paths inside production crate** | 1. Production `markdown-core` still compiles `lib::events` (`lib.rs:43–72`) and `bin/markdown-core --events` (`bin/markdown-core.rs:39–40`) calling `parser::parse` (`parser.rs:204–243`) with linear `Definitions(Vec<String>)` (`.iter().any(...)` at `parser.rs:188, 196`), `subtokenize::subtokenize` (`subtokenize.rs:80–156`), and monolithic `to_ast::Compiler` (`to_ast.rs:80–2780`). *(Note: `oracle::baseline_parse` at `oracle.rs:12–15` is an intentional differential test oracle, not a production entry, but keeping its backing modules inside the production library bloats and couples `markdown-core-rs` rather than isolating it in a `[dev-dependencies]` crate.)*<br>2. Inside `session::driver`, `resolve_nested_links` (`driver.rs:8867–8913`) duplicates `subtokenize::subtokenize_cut`, and `to_ast::compile_tile_items` (`to_ast.rs:2783–3928`) duplicates `to_ast::Compiler` over `TileItem`.<br>3. Throwaway compile: `scan_tile_at` (`driver.rs:6572–6581`) runs `compile_block_record(..., &[], false)` solely to check `chain_break(&items)` and discards the resulting `Vec<TileItem>`. | Duplicate subtokenization loops, two parallel AST lowering compilers, and throwaway compilation passes coexist inside the production crate. |
| `G-ARCH-2` | **Five stacked passes, four overlapping IRs, and quadruple retention per tile** | 1. Pass 1 (`scan_tile_once`, `driver.rs:6660–7376`) emits untyped `Vec<Event>` (~235 `event::Name` tags, `64` bytes per `Event` on 64-bit targets) and runs 13 post-hoc `EditMap` splicers (`resolve::Name`, `resolve.rs:29–85`).<br>2. Pass 2 (`run_inline_host`, `driver.rs:8501–8739`) emits per-host `sub_events: Vec<Event>`.<br>3. Pass 3 (`compile_tile_events`, `driver.rs:9088–9108`) clones `block_events` and every host's `sub_events`, splices them via `EditMap::consume`, and compiles `Vec<TileItem>`.<br>4. Pass 4 (`unite`, `driver.rs:4411–4702`) re-runs `settle`, `recouple`, and `bond`/`part` (`TileRecord.alone`).<br>5. Pass 5 (`ScopeDriver` in `drive.rs:806–1987` + `Reader` in `read.rs:509–1779` + `tile_mark` in `tree.rs:2576–3216`) runs a second AST-assembly state machine (`Level`, `Frame`, `Run`, `Held`, `Def`, `Seam`) while re-walking `block_events` + `sub_events` to pair `Token`s and hash 43 `ast::Kind` arms.<br>6. `TileRecord` (`session/tree.rs:536–573`) permanently retains `block_events: Arc<Vec<Event>>`, `inline_slots[*].data.sub_events: Vec<Event>`, `rel_items: Arc<Vec<TileItem>>`, and `alone: Option<Arc<[Arc<TileRecord>]>>`. | Stacked state machines (`state::Name` + `resolve::Name` + `to_ast` + `unite` + `ScopeDriver` + `Reader`) redundantly re-encode and re-walk the same syntax facts four times. |
| `G-ARCH-3` | **Dead `DialectProfile` topological table; hardcoded mutual construct transitions** | 1. `RuleCtx` and `StepOutcome` specified in `docs/architecture/incremental-engine.md:75–106` **do not exist anywhere in code**.<br>2. `DialectProfile::ordered_per_phase` and `DialectProfile::rules_in` (`session/profile.rs:290, 352–355`) have **zero callers in `src/`** (called only in `tests/freeze.rs:51`). Reordering rules via `before`/`after` changes `ProfileId` without changing execution.<br>3. Dispatch is hardcoded in static arrays: `document::CONTAINERS` (`construct/document.rs:27–33`, where `BlockQuote` and `ListItem` ignore `RuleId`), `flow::CHOICE` (`construct/flow.rs:37–98`, where `BlankLine` and `Paragraph` bypass `RuleId`), `content::definition_before` (`construct/content.rs:92–103`, ignoring `RuleId::REFERENCE_DEF`), `text::CHOICE` (`construct/text.rs:47–136`), `string::CHOICE` (`construct/string.rs:26–39`), and index-to-`RuleId` switches in `choice.rs:123–177`.<br>4. Ad-hoc `tokenizer.has_feature(...)` checks are scattered across `attributes.rs`, `label_end.rs`, `attention.rs`, `block_identifier.rs`, `task_list_item_check.rs`, and `text.rs`. | Syntax constructs schedule each other directly via `State::Next(StateName::...)` / `State::Redo(...)`; the core is not the scheduler, and `DialectProfile` is an unused parallel table. |
| `G-ARCH-4` | **Leaky core ownership (`Tokenizer` embeds 65+ construct-specific fields)** | `Tokenizer<'a>` (`tokenizer.rs:1134–1330`) embeds `document: Document` (with boxed `child: Option<Box<Tokenizer>>` and directive `closer`), `ahead: Ahead`, `term: Option<usize>` (definition term), `resumed` / `cell` (table cell flags altering inline backtick `\|` escaping), `flow: FlowState` (`Table`, `TableRow`, `Raw(RawLeaf)`, `Line(LineLeaf)`), `brackets: Brackets` (Pandoc `CiteScan`, `Floor`, `Author`, `Far`, `Fate`), `lots: Vec<Lot>`, `lex: (LexMode, LexMode)`, `ends: SpanEnds` (64-bit bitmask hardcoding backticks, `$`, `%%`, HTML closers, quotes, `@key`), and `roles: BTreeMap<usize, BareRole>`. | Zero ownership firewall between core and grammar. Modifying or adding syntax touches 14+ central core files (`state.rs`, `resolve.rs`, `event.rs`, `choice.rs`, `tokenizer.rs`, `to_ast.rs` ×2, `tree.rs`, `scope.rs`, `drive.rs`, `read.rs`, `driver.rs`, `profile.rs`, `construct/{document,flow,text}.rs`). |

### 1.2 Local Edit Performance Gaps Across Front, Middle, and Tail (`G-PERF`)

| ID | Edit Scenario | Exact Code Evidence | Complexity Defect & Gate Status |
| --- | --- | --- | --- |
| `G-PERF-1` | **Repeated front (BOF) / midpoint insertions and duplicate-definition edits** | 1. `OrderKey(Vec<u64>)` (`session/index.rs:16–148`) starts at `1 << 24` in one unsigned `u64` limb; after ~24–64 repeated BOF or midpoint insertions, `OrderKey::between` (`index.rs:50–75, 106–113`) appends new `u64` limbs (`O(K)` key length after `K` local insertions).<br>2. `DefSlot` (`session/index.rs:250–254`) stores `candidates: Vec<((OrderKey, u32), Candidate)>` and `dependents: Vec<HostId>` as flat vectors, shifting and cloning `Θ(c)` entries whenever a label has `c = Θ(B)` duplicate definitions. | Degrades to **`O(K log B)`** under sustained BOF/midpoint typing and **`Θ(B)`** vector shifts/clones on duplicate-label edits. |
| `G-PERF-2` | **Container header, attribute, list-tightness, table-alignment, and `#id#` edits** | Editing fenced code info/attributes (` ```rust ` -> ` ```ts `), callout type/attributes (`> [!NOTE]` -> `> [!TIP]`), list tight/loose blank line, table delimiter alignment (`:-` -> `-:` with column count unchanged), or trailing `#id#` triggers `Finder::reach` -> `Finder::sweep` (`session/driver.rs:1272–1447`) across **every enclosed tile** `first..=last` to emit `Cause::Container`, even though zero interior tile nodes or tokens changed. When `cast.is_empty()` (`driver.rs:1432–1437`, e.g. `#id#` attachment), `sweep` invokes `Reader::around` (`O(log B)`) per tile. | **`O(B_container)` to `O(B_container log B)`** in core and **`O(B_container)`** part re-reads in `markdown-core-lsp` (`language-server.md` `G8`). Masked in `check-rust-sublinear.mjs:18, 92–95` by subtracting `PER_TILE = 1200` instructions per listed tile (`LISTED`). |
| `G-PERF-3` | **Wide-table pipe (`\|`) edits in body rows vs column-count changes** | Body row `\|` edit shifts `cells_before` baked into `own_mark` on every subsequent piece of the row (`Finder::spread`, `driver.rs:1146–1155`), widening `touched` to the row end (`O(row_pieces)` even for untouched suffix cells within `columns`). Meanwhile, head/delimiter column-count edits (`old_cols != new_cols`) re-tokenize all body rows from raw bytes instead of only adjusting row cell padding/truncation at the `columns` boundary. | **`O(row_pieces)`** on single-row body pipe edits (`wide-table-pipe` only tests 1,000 cells ≈ 10 tiles, hiding linear scaling inside `1.5×`). |
| `G-PERF-4` | **Multi-line inline spans (`Hull::bond`), loose-end `couple` (`O(K^2)`), and long URLs/titles/attributes** | 1. `bond` (`driver.rs:4168–4278`) physically merges `K` line tiles into one monolithic `TileRecord` when `<...>`, `[a](url\n...)`, or `{#id\n.cls}` crosses lines; any edit inside runs `part` (`4303–4405`), doubling `ask` (`2711–2892`), and re-bonds all `K` lines (`O(bytes_in_hull)`).<br>2. `couple` (`brackets` at `driver.rs:5117–5197`) loops `paired` up to `hosts.len() + 1` passes across `tied` paragraph lines (`O(K^2)` worst case when `K` lines hold unmatched `[` without cascading changes).<br>3. `LexMode::veil` (`driver.rs:2553–2706`) only covers raw code/formula/comment/HTML `> 16 KiB`; a `40 KiB` link destination, title, or `{...}` attribute span copies and rescans `O(span_bytes)` via doubling `scratch: Vec<u8>`. | **`O(bytes_in_hull)`** on multi-line inline spans, **`O(K^2)`** worst-case bracket coupling across multi-line paragraphs with static loose ends, and **`O(span_bytes)`** on interior edits around long destinations/titles/attributes. |
| `G-PERF-5` | **Tail (EOF) appends with prior EOF-reaching lookahead** | Any earlier opener whose lookahead reached EOF (`TileSummary.far == old_total_bytes`, `driver.rs:7337`, `raw_lines.rs:286, 347`, e.g. unclosed `> %%` or fence) satisfies `far >= dirty_old_start` in `reopen` (`driver.rs:1794–1814`) on every EOF append, re-evaluating `closes_at` on each reopened opener tile even when the affected EOF line cannot close it. | Unnecessary **`O(k log B)`** opener re-evaluations on every keystroke appended at EOF when `k` unclosed lookaheads exist earlier in the document. |
| `G-PERF-6` | **Double `Vec<u8>` rope copying and per-line boxed child `Tokenizer` allocations** | 1. `scan_tile_once` (`driver.rs:6666–6679`) copies `>= 2 KiB` (`window: Vec<u8>`) out of `TextStore`, doubling and restarting from tile byte 0 on `need_larger_window`.<br>2. `replace_tiles` (`driver.rs:2165`) copies `tile_buf: Vec<u8>` a second time for inline hosts and AST lowering.<br>3. `document::prepare_tile` (`document.rs:146`), `probe_line_prefix` (`driver.rs:6389`), `line_indent_after_containers` (`8150`), and `table::flow_start` allocate fresh parent + boxed `child` `Tokenizer`s and `Vec<Event>` buffers per probed line. | High constant-factor allocation churn on every edited piece, preventing zero-copy rope scanning. |
| `G-PERF-7` | **Read-time full subtree deep-cloning (`clone_shifted`)** | `ScopeDriver` (`session/drive.rs`) invokes `tree::clone_shifted` (`session/tree.rs:2265–2554`) across all 43 `ast::Kind` variants, deep-cloning every `Node`, `Vec<Node>`, `String`, and `Attributes` just to add `tile_start` to relative spans. | Unnecessary heap allocations on every `tile_nodes_in` and `materialize_ast` reader call. |
| `G-PERF-8` | **Benchmark & gate blind spots (`SPREAD` averaging and `bench_edits.rs` omissions)** | 1. `examples/sublinear.rs:180–191` sums instruction counts across 16 `SPREAD` positions on long lines, averaging out single-cut worst-case spikes.<br>2. `examples/bench_edits.rs:419` enforces the hard `p95 <= 20%` gate only on `[s1, s7..s12]`, omitting `s2..s6`. | Worst-case single-position spikes on long lines and container metadata edits can regress without failing CI. |

### 1.3 Full-Featured LSP and "LSP as Source of Command" Gaps (`G-LSP`)

| ID | Gap Area | Exact Code Evidence (`packages/markdown-core-lsp/` & Bindings) | Functional & Architectural Impact |
| --- | --- | --- | --- |
| `G-LSP-1` | **No inbound syntax-to-rich-text formatting command stream ("LSP as source of command")** | 1. `Server::change` (`server.rs:282–308`) and `Document::commit` (`document.rs:73–80`) apply `EditDiff` to `Ledger`, discard `EditDiff`, and emit **only** `textDocument/publishDiagnostics`.<br>2. When the user types `*ABC*`, transitioning `*` from `MarkState::Unclosed` to `MarkState::Paired` and forming `Kind::Emphasis`, **nothing notifies the editor** that `0..5` is now an `Emphasis` span with content `"ABC"` (`1..4`) and collapsible/strippable delimiters `0..1` and `4..5`.<br>3. `semanticTokens` (`facts.rs:68–121, 575–636`, `features.rs:66–189`) cannot substitute: it erases `MarkRole`, `Partner`, `TokenOwner`, 22 of 27 nested outer styles (`Category::style` at `facts.rs:111–120` drops `Mark` `==…==`, `Insertion` `++…++`, `Superscript`, `Subscript`, `Span`, `Callout`, `List`, `Table`, `Cite`), all node payloads (`Heading.level`, `Link.destination`, `Callout.variant`, `TaskStatus`, `Attributes`, unescaped `Text.literal`), uses 27 non-standard token type names (`facts.rs:11–39`), and re-encodes the **entire document (`O(T log n)`)** on every `semanticTokens/full/delta` (`server.rs:378`). | Rich-text and hybrid WYSIWYG editors cannot use `markdown-core-lsp` as their live formatting command source when users type Markdown syntax (`*ABC*`, `**bold**`, `# H1`, `- [ ] `, `> [!note]`, `[text](url)`, ```` ```lang ````). |
| `G-LSP-2` | **No outbound grammar-verified rich-editor formatting & structural commands** | Zero support for `workspace/executeCommand`, `textDocument/onTypeFormatting`, or `textDocument/codeAction` in `server.rs:193–224, 336–426`. | Editors must hardcode Markdown syntax rules for toolbar/shortcut commands (toggle bold/italic/code/strikethrough/mark, set heading level, wrap link/callout/quote/list, toggle task box, `Enter` list/quote continuation & empty-item breakout, table row/column edits), violating the single-grammar principle (`R1`). |
| `G-LSP-3` | **No in-process cross-platform LSP package for Swift, Kotlin, or ES** | `packages/markdown-core-lsp/Cargo.toml:15–17` builds only a stdio JSON-RPC binary (`src/main.rs`). No C ABI header, no `xcframework` export, no JNI/Kotlin Native binding, and no WASM binding exist (unlike the pre-`#530` C `MarkdownCoreLSP` bindings removed in `120ddeb`). | iOS, Android, and browser editors cannot spawn stdio subprocesses and have no in-process LSP package to call. |
| `G-LSP-4` | **Missing cursor `Context`, schema `Slot`s, `spell`, `cues`, and `textDocument/completion`** | `Context`, the 14 schema `Slot` kinds (`dest`, `anchor`, `label`, `footnote`, `bib`, `specimen`, `name`, `id`, `class`, `record`, `variant`, `info`, `field`, `value`), `spell`, and `cues` from `docs/plans/2026-10-23-lsp-completion-engine.md` were deleted with C in `120ddeb` and not yet built on the Rust `Snapshot`. | No grammar-verified IntelliSense completion (`[[cross-links`, `](#anchors`, `[^footnotes`, `[@citations`, `{.classes #ids}`, `> [!variants]`, ```` ```languages ````, YAML frontmatter properties). |
| `G-LSP-5` | **Incomplete standard LSP 3.17 intelligence, refactoring, and core surface (`G3–G6`)** | 1. `definition` & `references` (`features.rs:907–985`) only resolve `[ref]` link labels—missing footnotes `[^id]` (`G3`, despite `RelationIndex` already indexing `DefKey::Footnote` at `session/index.rs:158`!), `#heading-anchor`, `#block-id#`, `[[CrossLink]]`, `[@cite]`, and `#topic`.<br>2. `documentLink` (`features.rs:484, 551`) explicitly drops `#anchor` links and `CrossLink`/`CrossEmbed`.<br>3. `documentSymbol` (`features.rs:323–369`) omits frontmatter, callouts, tables, code/formula/directive blocks, definitions, and footnotes.<br>4. Missing `prepareRename`/`rename`, `codeAction` quick fixes, `selectionRange`, `inlayHint`, `codeLens`, `textDocument/diagnostic` (pull), `formatting`/`rangeFormatting` (canonical AST writer), `workspace/symbol`, `callHierarchy`, `$/cancelRequest`, `Unit::Utf32` (`G4`), `Feature::name` (`G5`), and `SourceText::line_end` (`G6`). | Not yet a full-featured Markdown LSP. |
| `G-LSP-6` | **Duplicated tree/syntax logic inside `markdown-core-lsp`** | 1. `Ledger::read` (`ledger.rs:377–398`) calls `tile_nodes_in` and `tile_tokens_in` separately, traversing `TileTree` and running `ScopeDriver` twice per part.<br>2. Four separate manual multi-part inline share stitchers in `markdown-core-lsp`: heuristic token-probing (`facts.rs:455–485`), `facts::whole` (`facts.rs:301–339`), `features::joins` + `link_bounds` (`features.rs:695–740`), and `features::label_at` (`features.rs:782–831`).<br>3. Manual heading display-text reconstruction (`facts.rs:181–219`, `features.rs:256–320`) and hardcoded `fenced()` diagnostic check (`facts.rs:406–413`). | Violates single-model ownership: `TileTree` already maintains cross-piece `Spans` monoids in core, yet LSP re-infers and re-stitches part shares with fragile heuristics. |

---

## Part II — Target First-Principles Architecture & Code-Level Blueprint

> **Identifier Convention Note**: All Rust code blueprints targeting
> `packages/markdown-core-rs` strictly obey `packages/markdown-core-rs/tests/names.rs`
> (zero word segments containing `g`, `j`, or `y` outside the `STANDARD` and
> `OUTSIDE` allowlists) and `packages/markdown-core-rs/tests/modules.rs` (zero
> interior mutability, strictly acyclic downward module imports, UTF-16/UTF-32
> arithmetic isolated to `crate::text`).

### 2.1 Eight-Tier Acyclic Single-Writer Ownership DAG

To guarantee **zero dependency cycles** (`Axiom 4`) and **zero namespace
exceptions** in `tests/modules.rs`, shared leaf vocabulary types sit at `L0`
(`ast`, `contract`), pure syntax-blind text/tree primitives sit at top-level
`L1` (`text`, `sum`, `util`—with `session` re-exporting `{SourceText, TextEdit,
Unit}` for public API stability), and callback/navigator traits (`ElementSpec`,
`BlockProbe`, `InlineProbe`, `SpanAhead`, `PhaseTable`) sit in `L2` (`kernel`),
so `L0`–`L3` forbid `crate::session` unconditionally:

```mermaid
flowchart TD
    L0["L0 Vocabulary & AST (ast, contract)<br/>Node, Kind, Bounds, RuleId, Phase, Feature,<br/>MarkRole, MarkState, DefKey, DefRecord, ElemState, TapeRec, TapeAux"]
    L1["L1 Text & SumTree Primitives (text, sum, util)<br/>TextStore (512..=2048 B leaves), SumTree, PositionMap, RopeCursor,<br/>LineScan, RowScan, CloserMask, UTF-8/16/32 conversions"]
    L2["L2 Kernel (kernel::{probe, table, pair, inline, run})<br/>ElementSpec, SpanAhead, PhaseTable, BlockProbe, InlineProbe,<br/>unified inline cursor & pairing, BarrenCache, TapeBuilder (sole scheduler & TapeRec writer)"]
    L3["L3 Elements (element::*)<br/>Isolated stateless ElementSpec implementations + element::ALL"]
    L4["L4 Persistent Session State (session::{profile, tree, scope, index, driver})<br/>DialectProfile, TileTree (impl SpanAhead), RelationIndex, Snapshot, EditDiff"]
    L5["L5 Pure Readers & Planners (session::{read, context, command, format}, dump)<br/>TapeWalker, TilePart, WholeConstruct, CursorContext, EditPlan, Formatter"]
    L6["L6 Parser Wire/FFI Edge (wire, ffi)<br/>MCB4 codec & parser C ABI / WASM exports"]
    L7["L7 Command-LSP Crate (markdown-core-lsp)<br/>Zero-I/O LspEngine (public markdown_core::{ast, session} only) + stdio CLI & LSP C/WASM ABI"]

    L1 --> L0
    L2 --> L1
    L2 --> L0
    L3 --> L2
    L3 --> L1
    L3 --> L0
    L4 --> L3
    L4 --> L2
    L4 --> L1
    L4 --> L0
    L5 --> L4
    L5 --> L2
    L5 --> L1
    L5 --> L0
    L6 --> L5
    L6 --> L1
    L6 --> L0
    L7 --> L5
    L7 --> L0
```

| Tier | Module Path | Sole Writer Of | Allowed Internal Imports (`tests/modules.rs` `FORBIDDEN` Gate) | Hard Prohibitions |
| --- | --- | --- | --- | --- |
| **L0** | `ast`, `contract` | Pure value types (`Node`, `TapeRec`, `TapeAux`, `ElemState`, `RuleId`, `Phase`, `Feature`, `MarkRole`, `MarkState`, `DefKey`, `DefRecord`, `Miss`, closer monoid records) | `ast` (`contract` may import `ast`; `ast` imports nothing in crate) | Zero upward imports to `text`, `sum`, `util`, `kernel`, `element`, `session`, `wire`, `ffi`. |
| **L1** | `text`, `sum`, `util` | `TextStore` (`512..=2048` B leaves), `SumTree`, `PositionMap`, `TextStats`, `RopeCursor` | `L0` (`ast`, `contract`), `sum`, `util` | Zero syntax awareness; `src/text.rs` is the sole module performing UTF-16/UTF-32 code-unit math (`session` only `pub use`s `{SourceText, TextEdit, Unit}`). |
| **L2** | `kernel::*` (`probe`, `table`, `pair`, `inline`, `run`) | `PhaseTable`, two-stage inline stacks (`BraState` / `DelimState`), `BarrenCache`, `TapeBuilder` -> `(Arc<[TapeRec]>, Arc<TapeAux>)` | `L0`, `L1` (`text`, `sum`, `util`) | **Never** imports `element::*`, `session::*`, `wire`, or `ffi`. Receives `&PhaseTable`, `DefLookup<'_>`, and `SpanAhead<'_>` (`SpanOps`) as parameters. |
| **L3** | `element::*` | Nothing persistent (returns `Copy` `ElemState` and `ProbeOutcome` / `InlineOutcome` to `L2`) | `L0`, `L1` (`text::RopeCursor`, `util`), `L2` (`kernel::probe`) | **Never** imports sibling `element::<other>` modules (except `element/mod.rs` assembling `ALL`), **never** imports `session::*`, `wire`, or `ffi` (zero exceptions). |
| **L4** | `session::{profile, tree, scope, index, driver}` | `DialectProfile`, `PieceRecord`, `TileTree` (`impl SpanAhead`), `RelationIndex`, `DriverState`, `Snapshot`, `EditDiff` | `L0`–`L3` | Never imports `L5` (`read`, `context`, `command`, `format`) or `L6` (`wire`, `ffi`). Zero inline/block grammar rules in `driver`. |
| **L5** | `session::{read, context, command, format}`, `dump` | Nothing persistent (pure projections over `&Snapshot`) | `L0`–`L2`, `L4` read-only fields (`DriverState`, `DialectProfile::spec_of`), **never** `session::driver` transaction writers or `L6` | Zero mutation, zero parse-counter increments, zero interior mutability. |
| **L6** | `wire`, `ffi` | `MCB4` buffers and C ABI handles for `markdown-core` | `L0`, `L1` (`SourceText`), `L4` (`Session`), `L5` | Zero syntax logic or manual UTF-16/UTF-32 arithmetic. |
| **L7** | `packages/markdown-core-lsp` | `LspEngine`, `DocState`, stdio JSON-RPC framing, and `markdown_core_lsp.h` FFI | Public `markdown_core::{ast, session}` items allowlisted in `tests/surface.rs` (`L0` + `L5` re-exports **only**—never `markdown_core::{wire, ffi}`) | Zero regexes, zero manual multi-part share stitchers, zero `pub(crate)` or `#[doc(hidden)]` access, zero file/network I/O inside `LspEngine`. |

---

### 2.2 Core–Element Callback Protocol and Exact 16-Byte `TapeRec` Blueprint

#### 2.2.1 Exact 16-Byte `TapeRec`, `ElemState`, `TapeAux`, and Cross-Piece `FoldPrior` Storage (`src/contract.rs`)

Both `TextStore` leaf chunks (`text.rs`: `LEAF_MIN = 512`, `LEAF_AIM = 1024`,
`LEAF_MAX = 2048`) and syntax `PieceRecord` cuts use the **same uniform
`512..=2048` UTF-8 byte envelope** (exceeded only by an indivisible atomic token
such as an unbroken word or uncut atomic line header).

Every `PieceRecord` stores **one immutable packed relative tape**
`Arc<[TapeRec]>` plus an immutable side-table `Arc<TapeAux>`. Both `TapeRec` and
`ElemState` are `#[repr(C)]` and compile-time asserted to **exact 16 bytes**:

```rust
// packages/markdown-core-rs/src/contract.rs

use crate::ast::{Attributes, Bounds};

#[derive(Clone, Copy, Debug, Default, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct RuleId(pub u16);

#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub enum Phase {
    Envelope,
    Container,
    FlowLeaf,
    ContentDef,
    InlineLexical,
    Bracket,
    Delimiter,
    PostText,
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum MarkRole {
    Open = 0,
    Close = 1,
    Inner = 2,
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum MarkState {
    Paired = 0,
    Unclosed = 1,
    Unmatched = 2,
    Unresolved = 3,
}

/// Exact 16-byte opaque state carried for an open container or block/inline construct.
/// Interpreted exclusively by the owning `ElementSpec` callbacks (`rule`).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
pub struct ElemState {
    pub rule: RuleId,  // 2B (offset 0)
    pub flag: u16,     // 2B (offset 2)
    pub word_a: u32,   // 4B (offset 4)
    pub word_b: u32,   // 4B (offset 8)
    pub aux: u32,      // 4B (offset 12): index into `TapeAux` texts/attrs (`u32::MAX` when unused)
}

const _: () = assert!(core::mem::size_of::<ElemState>() == 16);

/// Flag bit on `RecTag::Exit`: `Exit` carries a cross-piece `FoldPrior` `updated_prior` in `TapeAux::states[link]`.
pub const EXIT_FOLDED: u8 = 1;

/// Packed `u8` tag inside `TapeRec`:
/// - `0`: `Enter` (`rule_or_depth = RuleId.0`, `link = state_slot` into `TapeAux::states`
///   and parallel `TapeAux::mates` holding local mate `Exit` tape index or `u32::MAX` if cross-piece)
/// - `1`: `Exit`  (`rule_or_depth = RuleId.0`; if `flag & EXIT_FOLDED == 0`, `link = local mate Enter`
///   tape index or `u32::MAX`; if `flag & EXIT_FOLDED != 0`, `link = state_slot` in `TapeAux::states`
///   storing cross-piece `FoldPrior::updated_prior`)
/// - `2`: `Content` (`flag & 1 = has_escapes`, `link = TapeAux::texts` slot or `u32::MAX`)
/// - `3`: `Prefix`  (`rule_or_depth = enclosing container depth`)
/// - `4`: `Space`   (`flag & 1 = is_line_break`)
/// - `5`: `Literal` (refused marker bytes)
/// - `16..=27`: `Delimiter` (`16 + (role as u8) * 4 + (state as u8)`,
///   `rule_or_depth = owning RuleId.0`, `link = local mate Delimiter tape index or u32::MAX`)
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RecTag(pub u8);

/// Exact 16-byte relative syntax record: the sole syntax IR stored on `PieceRecord`.
#[repr(C)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct TapeRec {
    pub rel_start: u32,     // 4B (offset 0): piece-relative start byte
    pub rel_end: u32,       // 4B (offset 4): piece-relative end byte
    pub link: u32,          // 4B (offset 8): `TapeAux` slot or local mate index (`u32::MAX` if none)
    pub tag: RecTag,        // 1B (offset 12): `Enter`, `Exit`, or lossless `Leaf` kind
    pub flag: u8,           // 1B (offset 13): construct/leaf bitflags
    pub rule_or_depth: u16, // 2B (offset 14): `RuleId.0` or container `depth`
}

const _: () = assert!(core::mem::size_of::<TapeRec>() == 16);

/// Per-piece immutable side table referenced by `TapeRec.link` and `ElemState.aux`.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct TapeAux {
    /// Complete 16-byte `ElemState` for every `RecTag::Enter` (and cross-piece `EXIT_FOLDED` `Exit`).
    pub states: Box<[ElemState]>,
    /// Parallel to `states`: local mate `Exit` tape index for each `Enter` (`u32::MAX` when cross-piece).
    pub mates: Box<[u32]>,
    /// Unescaped text slices, fence info strings, labels, and anchors.
    pub texts: Box<[Box<str>]>,
    /// Parsed `ast::Attributes` tables.
    pub attrs: Box<[Attributes]>,
}

/// Uniform failure classification for `MarkState` (`Unclosed` vs `Literal`) and `BarrenCache`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Miss {
    /// Input reached piece/host/document border while construct remained completable.
    Exhausted { read_to: usize },
    /// Byte at `at` made completion syntactically impossible regardless of suffix bytes.
    Refused { at: usize },
}

/// Normalized semantic definition key shared across L0..L5.
#[derive(Clone, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub enum DefKey {
    LinkRef(String),
    Footnote(String),
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DefRecord {
    pub local_ord: u32,
    pub key: DefKey,
    pub destination: String,
    pub title: Option<String>,
    pub bounds: Bounds,
}
```

- **How `SemanticHooks::lower` and cross-piece `FoldPrior` read/write `ElemState` without mutating earlier pieces**:
  1. **Every `Enter` owns a full 16-byte `ElemState`**: `rec.link` indexes
     `aux.states[rec.link as usize]` (full `ElemState`, including `ElemState.aux`
     into `aux.texts` / `aux.attrs`) and `aux.mates[rec.link as usize]` (local
     mate `Exit` tape index in `O(1)`).
  2. **Same-piece `FoldPrior`**: When `prior_peer`'s `Enter` resides in the
     current piece's active `TapeBuilder`, `TapeBuilder` overwrites
     `states[enter_slot] = updated_prior` in place before sealing `Arc<TapeAux>`.
  3. **Cross-piece `FoldPrior` (earlier pieces remain 100% immutable)**: When
     `prior_peer` opened in an earlier piece, the folding piece emits
     `RecTag::Exit` with `flag = EXIT_FOLDED` and `link = fold_slot`
     (`aux.states[fold_slot] = updated_prior`), and publishes a right-wins
     `PeerTail` summary into `TileTree`'s associative `Peers` monoid
     (`session/scope.rs`). When `TapeWalker` (`L5`) lowers any piece of a
     multi-piece block or container run in `O(log B)`, it queries the run's
     effective state `whole_peer_tail.unwrap_or(opener_enter_state)`.
  4. **Exact `EditDiff` reporting for cross-piece `FoldPrior`**:
     - If `updated_prior.rule != opener_state.rule` (specifically Setext
       `Paragraph <-> Heading` promotion/demotion, which changes the block's AST
       `Kind` family and every interior token's semantic category from `TEXT` to
       `HEADING`), all `P_para` tiles of that multi-tile paragraph change their
       tile-local projection and are reported in `EditDiff::tiles`
       (`O(log B + P_para)`, output-sensitive).
     - If `updated_prior.rule == opener_state.rule` (standalone `#id#` or
       `{attrs}` attaching/detaching on an enclosing `List`, `Callout`, `Table`,
       or multi-tile `Paragraph`, or editing `===` <-> `---` on an existing
       Setext `Heading`), only the edited tail tile enters `EditDiff::tiles`
       while the run's shell update emits **one** `ContainerDelta` in `O(log B)`
       (§2.3.2).

#### 2.2.2 Zero-Copy `RopeCursor` (`src/text.rs`, `L1`)

```rust
// packages/markdown-core-rs/src/text.rs (RopeCursor excerpt)

use crate::ast::Bounds;
use crate::util::line::{Line, LineScan};
use crate::util::row::RowScan;

/// Zero-copy cursor reading directly across `TextStore` leaf slices (`512..=2048` B).
/// Fast-path byte peeks read from `chunk: &'a [u8]` in `O(1)` without copying windows.
#[derive(Clone, Copy, Debug)]
pub struct RopeCursor<'a> {
    store: &'a TextStore,
    chunk: &'a [u8],
    chunk_base: usize,
    pos: usize,
    limit: usize,
}

impl<'a> RopeCursor<'a> {
    pub fn pos(&self) -> usize { self.pos }
    pub fn limit(&self) -> usize { self.limit }
    pub fn at_end(&self) -> bool { self.pos >= self.limit }

    #[inline]
    pub fn peek(&self) -> Option<u8> {
        if self.pos >= self.limit {
            return None;
        }
        let rel = self.pos - self.chunk_base;
        if let Some(&b) = self.chunk.get(rel) {
            Some(b)
        } else {
            self.store.byte_at(self.pos)
        }
    }

    pub fn peek_at(&self, offset: usize) -> Option<u8> {
        if offset >= self.limit {
            return None;
        }
        let rel = offset.saturating_sub(self.chunk_base);
        if offset >= self.chunk_base && rel < self.chunk.len() {
            Some(self.chunk[rel])
        } else {
            self.store.byte_at(offset)
        }
    }

    pub fn step(&mut self, n: usize) {
        self.pos = (self.pos + n).min(self.limit);
        if self.pos >= self.chunk_base + self.chunk.len() && self.pos < self.limit {
            let (leaf, base) = self.store.leaf_at(self.pos);
            self.chunk = leaf;
            self.chunk_base = base;
        }
    }

    pub fn line_end(&self, from: usize) -> usize { self.store.line_end_from(from) }
    pub fn line_scan(&self, bounds: Bounds) -> LineScan { self.store.scan(bounds) }
    pub fn row_scan(&self, bounds: Bounds) -> RowScan { self.store.row(bounds) }
    pub fn next_line_with(&self, from: usize, mask: Line) -> Option<usize> {
        self.store.line_from(from, mask)
    }
}
```

#### 2.2.3 Unified `ElementSpec` Callback Contract & Lazy-Continuation Protocol (`src/kernel/probe.rs`, `L2`)

To keep `Kernel` 100% free of construct-specific exceptions:
- There is **no** `can_interrupt_paragraph: bool` flag on `ElementSpec` (which
  could not express CommonMark's conditional rules such as ordered lists
  interrupting a paragraph only when `start == 1`, non-empty list items, or HTML
  flow types 1–6 vs type 7). Instead, `BlockHooks::open` reads
  `probe.prose_open` and `probe.prior_peer` directly under one uniform rule.
- There are **no** construct-specific `RecastProse` / `AttachMeta` enum variants
  in the kernel: any construct that transforms or folds into the immediately
  preceding peer in the active container scope (Setext underlines, standalone
  `#id#`, trailing block `{attrs}`) returns one general
  `ProbeOutcome::FoldPrior { next_pos, read_to, updated_prior, close_prior }`.

```rust
// packages/markdown-core-rs/src/kernel/probe.rs

use crate::ast::{Bounds, Kind, Node};
use crate::contract::{
    DefKey, DefRecord, ElemState, Feature, MarkRole, MarkState, Miss, OwnerId, Phase, RecTag,
    RuleId,
};
use crate::sum::SumTree;
use crate::text::RopeCursor;

/// 256-bit starter byte mask (`4 * u64`, `Copy`, `const`-constructible).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ByteMask(pub [u64; 4]);

impl ByteMask {
    pub const NONE: Self = Self([0; 4]);
    pub const ALL: Self = Self([u64::MAX; 4]);

    pub const fn of(bytes: &[u8]) -> Self {
        let mut bits = [0u64; 4];
        let mut i = 0;
        while i < bytes.len() {
            let b = bytes[i] as usize;
            bits[b >> 6] |= 1u64 << (b & 63);
            i += 1;
        }
        Self(bits)
    }

    #[inline]
    pub const fn has(&self, b: u8) -> bool {
        (self.0[(b as usize) >> 6] & (1u64 << (b & 63))) != 0
    }
}

/// Coordinate-free open bracket payload (zero byte offsets, zero absolute stack heights).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct StackBra {
    pub piece_owner: OwnerId,
    pub local_ord: u32,
    pub rule: RuleId,
    pub token: PairToken,
}

/// Stage-A bracket stack item in `SumTree<BraEntry>` (`BraStats { bra_count, has_link_barrier }`).
/// `LinkBarrier` is pushed **unconditionally** whenever a `Link` forms (independent of `below`!)
/// and obeys the idempotent seam law `LinkBarrier * LinkBarrier = LinkBarrier` on `concat_bra`,
/// keeping `|bra_entries| <= 1` across `10,000` consecutive links while preventing nested links
/// when `[` is later inserted at BOF (`Z [x` || `](u)` || `](v)` -> `[Z [x](u)](v)`).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BraEntry {
    Bra(StackBra),
    LinkBarrier,
}

/// Coordinate-free open attention delimiter payload (`rem_len: usize` preserves unrestricted
/// marker-run lengths `>= 65,536` without truncation or saturation; zero deferred closers!).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct StackDelim {
    pub piece_owner: OwnerId,
    pub local_ord: u32,
    pub rem_len: usize,
    pub token: PairToken,
}

/// Stage-B attention stack item in `SumTree<DelimEntry>`.
/// `ScopeFloor` is pushed **only** at a confirmed cross-piece `FormedBracket` opener from Stage A
/// (unclosed `[` and failed `[...]` are plain text in Stage B!), resetting `DelimStats.top_open_mask`
/// to `0`; `WordBreak` (idempotent `WordBreak * WordBreak = WordBreak`) resets `top_word_open_mask`
/// (`~` / `^`) across visible whitespace.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DelimEntry {
    Delim(StackDelim),
    ScopeFloor { piece_owner: OwnerId, local_ord: u32 },
    WordBreak,
}

/// Symmetric cross-piece pairing link stored on endpoint `PieceRecord`s so untouched
/// opener/closer pieces stay untouched when re-paired identically and are patched + emitted
/// into `EditDiff::tiles` in `O(log B)` whenever a cross-piece pair forms, breaks, or evicts.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct CrossMate {
    pub local_ord: u32,
    pub mate_owner: OwnerId,
    pub mate_ord: u32,
    pub rule: RuleId,
    pub used_len: usize,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct BraState {
    pub lex_mode: u8,
    pub entries: SumTree<BraEntry>,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct DelimState {
    pub entries: SumTree<DelimEntry>,
}

/// Associative Stage-A lexical/bracket transfer summary of a piece or `TileTree` subtree.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct BraFlow {
    pub text_entry_and_exit: bool,
    pub has_unmatched_ket_past_popped: bool,
    /// True whenever the subtree probed a protocol/`www.`/`:` autolink candidate (or `]` inside
    /// a URL extent) before opening a local deciding `Bra` above `popped_bras`—**including when
    /// `below` was empty (`recorded_bra_ctx == 0b00`)**! Ensures `see ` || `https://a.com x`
    /// invalidates `https://a.com` to plain `Text` when `[` is inserted at BOF (`0b00 -> 0b11`).
    pub depends_on_bra_ctx: bool,
    pub recorded_bra_ctx: u8,
    pub popped_bras: u32,
}

/// Associative Stage-B attention transfer summary of a piece or `TileTree` subtree
/// (zero deferred closers, zero hashes, zero absolute stack counts!).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct DelimFlow {
    pub popped_delims: u32,
    /// 28-bit OR-mask of every `can_close` run in the subtree whose backward search reached
    /// `below` past `popped_delims`—explicitly INCLUDING dual-flanking (`can_open && can_close`)
    /// runs that fell back to opening an internal pair (e.g. `a**b` in `xa**b** c` -> `**xa**b** c`).
    pub exposed_delim_close_mask: u32,
    pub exposed_word_close_mask: u32,
}

/// Associative Stage-C seam-bounded email run summary (`autolink_literal.rs:724-736, 753-780`):
/// computed over the **decoded** post-Stage-B `{Text, CharacterEscape, CharacterReference}` atom
/// stream (so `a&#64;b.c`, `a&#x40;b.c`, and `a\@b.c` decode to `@` and set `has_at = true` while
/// retaining whole-atom source span mappings), keeping `10,000`-line plain-text paragraphs and
/// `50 KiB` unbroken `@`-free words in strict `O(log P)`.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct EmailStats {
    pub all_email_chars: bool,
    pub lead_email_len: u32,
    pub tail_email_len: u32,
    pub lead_has_at: bool,
    pub tail_has_at: bool,
    pub has_at: bool,
}

/// Pure `L2` multi-piece closer & checkpoint seeker implemented by `TileTree` (`L4`) in production
/// and by `SliceAhead` in Stage 3 cut-invariance tests—wrapped in a `Copy` `SpanAhead<'a>`
/// function-pointer handle (`SpanAhead::of::<S: SpanOps>(&s)`) so static `ElementSpec`
/// callbacks stay concrete (`fn(&mut InlineProbe)`) without `L2`/`L3` ever importing `L4`.
pub trait SpanOps {
    /// Earliest maximal backtick run of exact length `open_ticks` in `[from..host_end)`.
    fn find_tick_run(&self, from: usize, open_ticks: usize, host_end: usize) -> Option<Bounds>;
    /// Earliest escape-insensitive multi-byte raw closer (`-->`, `?>`, `]]>`, `%%`).
    fn find_raw_close(&self, from: usize, kind: u8, host_end: usize) -> Option<Bounds>;
    /// Earliest escape-insensitive autolink delimiter (`>`, `<`, space, ASCII control).
    fn find_autolink_stop(&self, from: usize, host_end: usize) -> Option<(usize, u8)>;
    /// Earliest unescaped closer under backslash-parity tracking (`Formula`, `LinkTitle`, `Attrs`).
    fn find_esc_close(&self, from: usize, mode: u8, entry_escaped: bool, host_end: usize) -> Option<Bounds>;
    /// Earliest unescaped raw-destination stop enforcing `RESOURCE_DESTINATION_BALANCE_MAX = 32`.
    fn find_raw_dest_stop(&self, from: usize, entry_escaped: bool, host_end: usize) -> Result<usize, Miss>;
    /// Cross-piece GFM protocol/`www.` URL extent, `(paren_open, paren_close)` balance, and `trail` peel.
    fn find_url_extent(&self, from: usize, stop_on_ket: bool, host_end: usize) -> UrlExtent;
    /// Stage-A resume at earliest text-dirty piece via `O(log P * log K)` prefix `(popped_bras, pushed_bras)` composition.
    fn load_bra_state(&self, host: Bounds) -> (usize, BraState);
    /// Stage-A `O(log K)` `SumTree<BraEntry>` subtree skip (`concat_bra(below, &S.pushed_bras)`, zero rebasing).
    fn step_kept_bra_subtree(&self, at: usize, host_end: usize, state: &mut BraState) -> Option<usize>;
    /// Stage-B resume at earliest Stage-B-dirty piece via `O(log P * log K)` prefix `(popped_delims, pushed_delims)` composition.
    fn load_delim_state(&self, host: Bounds, from: usize) -> DelimState;
    /// Stage-B `O(log K)` `SumTree<DelimEntry>` subtree skip (`concat_delim(below, &S.pushed_delims)`, zero deferred closers!).
    fn step_kept_delim_subtree(&self, at: usize, host_end: usize, state: &mut DelimState) -> Option<usize>;
}

/// General continuation class managed by `Kernel` across lines and pieces.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FlowKind {
    /// Complete single-line block leaf (ATX heading, thematic break).
    OneLine,
    /// Enclosing container frame (`>`, list item, `: `, footnote, `:::`).
    Container { indent_cols: u16 },
    /// Multi-line raw leaf (`concrete = true` for fenced code, `$$`, `%%`, frontmatter, and
    /// HTML blocks; `concrete = false` for indented code so `< 4`-col containers may pierce).
    RawLeaf { concrete: bool, closer_mask: u16 },
    /// Interruptible prose leaf (eligible for lazy continuation across unmatched containers).
    Prose,
    /// Structured row/cell flow (pipe table header, delimiter rule, body rows).
    TableRows,
}

/// Scoped block probe passed from `Kernel` (`L2`) into `BlockHooks` (`L3`).
pub struct BlockProbe<'a, 'b> {
    pub features: u64,
    pub cursor: RopeCursor<'a>,
    pub line_bounds: Bounds,
    pub indent_cols: usize,
    pub at_doc_start: bool,
    /// True when an open `FlowKind::Prose` leaf (either at `matched_depth` or inside
    /// unmatched containers on a lazy candidate line) must be interrupted to open here.
    pub prose_open: bool,
    /// Immediately preceding peer construct at `matched_depth` **if and only if**
    /// `!is_lazy && !pierced` (`None` on lazy or container-pierced lines!).
    pub prior_peer: Option<ElemState>,
    pub containers: &'b [ElemState],
    sink: &'b mut ClaimSink,
}

impl BlockProbe<'_, '_> {
    pub fn has_feature(&self, feature: Feature) -> bool {
        (self.features & (1u64 << (feature.code() as u32))) != 0
    }
    pub fn emit_leaf(&mut self, bounds: Bounds, tag: RecTag, flag: u8, rule_or_depth: u16) {
        self.sink.push_leaf(bounds, tag, flag, rule_or_depth);
    }
    pub fn emit_host(&mut self, bounds: Bounds, slot: u16, in_cell: bool) {
        self.sink.push_host(bounds, slot, in_cell);
    }
    pub fn emit_def(&mut self, def: DefRecord) {
        self.sink.push_def(def);
    }
}

pub enum ProbeOutcome {
    /// Opens a new container or block construct on this line.
    Claim {
        next_pos: usize,
        read_to: usize,
        state: ElemState,
        flow: FlowKind,
    },
    /// Consumes `[probe.cursor.pos()..next_pos)` to transform or fold metadata into
    /// `probe.prior_peer` (valid **only** when `probe.prior_peer.is_some()`—never on lazy lines!).
    FoldPrior {
        next_pos: usize,
        read_to: usize,
        updated_prior: ElemState,
        close_prior: bool,
    },
    Miss(Miss),
}

pub enum ContOutcome {
    /// Container prefix or raw-leaf interior line matched; stays open at `next_pos`.
    Continue { next_pos: usize, state: ElemState },
    /// Closing fence/line matched; construct consumes closing line and exits at `next_pos`.
    Close { next_pos: usize, state: ElemState },
    /// Prefix/continuation did not match on this line.
    End { read_to: usize },
}

pub struct BlockHooks {
    pub open: fn(&mut BlockProbe<'_, '_>) -> ProbeOutcome,
    pub cont: Option<fn(&mut BlockProbe<'_, '_>, ElemState) -> ContOutcome>,
}

/// Scoped inline probe passed from `Kernel` (`L2`) into `InlineHooks` (`L3`).
pub struct InlineProbe<'a, 'b> {
    pub features: u64,
    pub cursor: RopeCursor<'a>,
    pub host_bounds: Bounds,
    pub host_delim: Option<u8>,
    pub prev_scalar: Option<char>,
    pub ahead: SpanAhead<'b>,
    sink: &'b mut InlineSink,
}

pub enum InlineOutcome {
    Atom {
        next_pos: usize,
        read_to: usize,
        state: ElemState,
    },
    Candidate {
        next_pos: usize,
        read_to: usize,
        token: PairToken,
    },
    Miss(Miss),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PairToken {
    pub rule: RuleId,
    pub group: u8,
    pub can_open: bool,
    pub can_close: bool,
    pub run_len: usize,
    pub flag: u16,
}

pub enum PairVerdict {
    Paired {
        state: ElemState,
        open_take: usize,
        close_take: usize,
        suffix_end: Option<usize>,
    },
    Unresolved {
        probed_def: DefKey,
        label_bounds: Bounds,
    },
    Pass,
}

pub struct InlineHooks {
    pub scan: fn(&mut InlineProbe<'_, '_>) -> InlineOutcome,
    pub pair: Option<fn(&PairCheck<'_>, PairToken, PairToken) -> PairVerdict>,
}

pub struct SemanticHooks {
    pub lower: fn(&LowerView<'_>, ElemState, Vec<Node>) -> Kind,
    pub slots: &'static [SlotSpec],
    pub spell: Option<fn(&SpellView<'_>, u8, &str, bool) -> Option<SpelledText>>,
    pub command: Option<CommandHooks>,
}

/// Self-contained static callback descriptor defined in `L2` and implemented in `L3`.
pub struct ElementSpec {
    pub id: RuleId,
    pub name: &'static str,
    pub phase: Phase,
    pub feature: Option<Feature>,
    pub starts: ByteMask,
    pub before: &'static [RuleId],
    pub after: &'static [RuleId],
    pub requires: &'static [RuleId],
    pub block: Option<BlockHooks>,
    pub inline: Option<InlineHooks>,
    pub semantic: SemanticHooks,
}
```

**Exact `Kernel::step_line` Protocol (`L2` — Lazy Continuation, `FoldPrior`, Raw-Leaf Blank Lines, Indented-Code Trailing Blanks, and Intermediate Closers)**:

The general invariant eliminating every construct-specific special case (such as
CommonMark Example 93 `> foo\n---` -> `BlockQuote(Paragraph("foo"))` +
`ThematicBreak`, CommonMark Example 63 `> foo\n===` ->
`BlockQuote(Paragraph("foo\n==="))`, lazy `#id#` / `{attrs}`, internal blank
lines inside fenced code / `$$` / HTML 1–5 / indented code, and trailing blank
lines excluded from indented code) is:
- **`FoldPrior` requires an active peer at the matched container depth**:
  `probe.prior_peer` is populated **if and only if `!is_lazy && !pierced`**
  (`matched_depth == stack.len()`). Whenever `matched_depth < stack.len()` (a
  lazy candidate line) or a new container pierced on this line (`pierced ==
  true`), `probe.prior_peer` is **`None`**, so every `FoldPrior` construct
  (`heading_setext`, `block_id`, trailing `{attrs}`) uniformly returns `Miss`,
  and **only an interrupting `ProbeOutcome::Claim`** (excluding `BlankLine` and
  the terminal `Paragraph` fallback) can interrupt the lazy `Prose` leaf!
- **Active `RawLeaf` & `TableRows` run `cont` *before* generic `BlankLine` closure**:
  - When `matched_depth < stack.len()` (`is_lazy`), a blank line **never**
    continues `Prose` or `RawLeaf` lazily: unmatched `stack[matched_depth..]`
    and `active_leaf` close first.
  - When `matched_depth == stack.len()` (`!is_lazy && !pierced`), any active
    non-prose leaf (`RawLeaf` or `TableRows`) runs `BlockHooks::cont` **first**,
    even on a blank line:
    - Fenced code (`raw_fence`), `FormulaBlock` (`$$` / `\[`), `Comment` (`%%`),
      `Frontmatter`, and `HtmlFlow` types `1..=5` return `ContOutcome::Continue`
      on interior blank lines so blank lines never truncate them!
    - `HtmlFlow` types `6` & `7` (`interleaves`) and `TableRows` return
      `ContOutcome::End` on a blank line, closing the leaf and falling through
      to Step 5 generic `BlankLine` handling.
    - Indented code (`code_indented`, `FlowKind::RawLeaf { concrete: false, .. }`,
      CommonMark §4.4 `filled_line *( eol *( blank_line eol ) filled_line )`)
      checks on a blank line whether a subsequent non-blank line in the same
      container scope continues with `indent_cols >= 4` (recording `read_to`
      through that deciding line): if **yes**, `cont` returns `Continue`
      (retaining interior blank lines); if **no**, `cont` returns `End` so
      trailing blank lines at the end of an indented code block close the block
      before the blank line and are emitted as ordinary `BlankLine`s!
- **Intermediate container closers (`ContOutcome::Close` at `d < stack.len()`)**:
  During Step 1 prefix matching, `Close` at depth `d` first closes `active_leaf`
  and all inner containers `stack[d + 1..]` (innermost-out), consumes the
  closing fence line, and then closes `stack[d]`.

```rust
// packages/markdown-core-rs/src/kernel/run.rs (Kernel::step_line core algorithm)

impl Kernel<'_> {
    pub fn step_line(&mut self, line: Bounds) {
        let mut cur = self.text.cursor_in(line);
        let mut matched_depth = 0usize;

        // 1. Existing container prefix continuation & intermediate fence closers (`0..stack.len()`).
        while matched_depth < self.stack.len() {
            let frame = self.stack[matched_depth];
            match self.call_cont(&mut cur, line, matched_depth, frame) {
                ContOutcome::Continue { next_pos, state } => {
                    cur.advance_to(next_pos);
                    self.stack[matched_depth] = state;
                    matched_depth += 1;
                }
                ContOutcome::Close { next_pos, state } => {
                    self.close_active_leaf(cur.pos());
                    self.close_containers_from(matched_depth + 1, cur.pos());
                    cur.advance_to(next_pos);
                    self.stack[matched_depth] = state;
                    self.close_containers_from(matched_depth, next_pos);
                    self.peer_at_depth.truncate(matched_depth);
                    return;
                }
                ContOutcome::End { .. } => break,
            }
        }

        // 2. New container piercing (`Phase::Container`), unless all existing prefixes matched
        //    and a concrete `FlowKind::RawLeaf { concrete: true, .. }` owns the interior lines.
        let concrete_raw = matched_depth == self.stack.len()
            && matches!(self.active_flow(), Some(FlowKind::RawLeaf { concrete: true, .. }));
        let mut pierced = false;
        if !concrete_raw {
            let prose_open = matches!(self.active_flow(), Some(FlowKind::Prose));
            while let Some((next_pos, state, flow)) =
                self.probe_open_container(&mut cur, line, matched_depth, prose_open && !pierced)
            {
                if !pierced {
                    self.close_active_leaf(cur.pos());
                    self.close_containers_from(matched_depth, cur.pos());
                    pierced = true;
                }
                cur.advance_to(next_pos);
                self.open_container(state, flow);
                matched_depth += 1;
            }
        }

        // 3. Unmatched container teardown: neither non-prose leaves nor blank lines can
        //    continue lazily across missing container prefixes (`matched_depth < stack.len()`).
        let blank_rest = is_blank_rest(cur);
        let mut is_lazy = !pierced && matched_depth < self.stack.len();
        if is_lazy && (blank_rest || !matches!(self.active_flow(), Some(FlowKind::Prose))) {
            self.close_active_leaf(cur.pos());
            self.close_containers_from(matched_depth, cur.pos());
            is_lazy = false;
        }

        // 4. Active non-prose multi-line leaf continuation (`RawLeaf` / `TableRows`) at full depth
        //    runs BEFORE generic blank-line closure so fenced code, `$$`, HTML 1-5, `%%`,
        //    frontmatter, and interior-blank indented code keep blank lines, while HTML 6-7,
        //    `TableRows`, and trailing-blank `code_indented` return `End` and fall through!
        if !is_lazy && !pierced && self.step_active_non_prose_leaf(&mut cur, line) {
            return;
        }

        // 5. Generic BlankLine closure (closes open `Prose` at `matched_depth == stack.len()`,
        //    marks enclosing `List` loose when followed by items, and emits blank line).
        if is_blank_rest(cur) {
            self.close_active_leaf(cur.pos());
            self.note_blank_line_at(matched_depth, line);
            return;
        }

        // 6. FlowLeaf dispatch:
        //    - Whenever `prose_open` holds (both ordinary full-depth continuation `foo\nbar` /
        //      `> foo\n> bar` where `!is_lazy`, and lazy continuation `> foo\nbar` where `is_lazy`),
        //      reaching the terminal `Paragraph` fallback (`self.is_prose_fallback(rule)`) appends
        //      the line to the open `FlowKind::Prose` host instead of closing and splitting it!
        //    - `prior_peer` is `Some` iff `!is_lazy && !pierced` (`FoldPrior` impossible on lazy lines).
        let prose_open = matches!(self.active_flow(), Some(FlowKind::Prose));
        let prior_peer = (!is_lazy && !pierced).then(|| self.prior_peer_at(matched_depth)).flatten();
        match self.dispatch_flow_leaf(&mut cur, line, matched_depth, prose_open, prior_peer) {
            FlowPick::Claim { rule, .. } if prose_open && self.is_prose_fallback(rule) => {
                self.append_prose_line(cur.pos(), line.end);
            }
            FlowPick::Claim { next_pos, state, flow, .. } => {
                self.close_active_leaf(cur.pos());
                if is_lazy {
                    self.close_containers_from(matched_depth, cur.pos());
                }
                self.commit_flow_claim(next_pos, line.end, state, flow);
            }
            FlowPick::FoldPrior { next_pos, updated_prior, close_prior } => {
                debug_assert!(!is_lazy && !pierced && prior_peer.is_some());
                self.commit_fold_prior(matched_depth, next_pos, updated_prior, close_prior);
            }
        }
    }
}
```

#### 2.2.4 Example Element Implementation & Honest Extensibility Touchpoint Contract

```rust
// packages/markdown-core-rs/src/element/topic.rs

use crate::ast::{Kind, Node};
use crate::contract::{ElemState, Feature, MarkRole, MarkState, Miss, Phase, RuleId};
use crate::kernel::probe::{
    ByteMask, CommandHooks, ElementSpec, InlineHooks, InlineOutcome, InlineProbe,
    LowerView, SemanticHooks, SlotSpec, SpellView, SpelledText,
};

#[derive(Clone, Copy, Eq, PartialEq)]
enum TopicPart {
    None,
    Other, // Unicode NUMBER or twitter-text joiners (`#2026` and `#1·2` alone are not topics)
    Word,  // Unicode LETTER | MARK | EMOJI | '_' | '-'
}

fn scan_topic(probe: &mut InlineProbe<'_, '_>) -> InlineOutcome {
    let start = probe.cursor.pos();
    if !opens_after_topic_border(probe.prev_scalar) {
        return InlineOutcome::Miss(Miss::Refused { at: start });
    }
    let mut cur = probe.cursor;
    cur.step(1); // '#'
    let name_start = cur.pos();
    let mut has_word = false;
    let mut read_to = name_start;

    while let Some(ch) = cur.peek_char() {
        match topic_part(ch) {
            TopicPart::Word => {
                has_word = true;
                cur.step(ch.len_utf8());
            }
            TopicPart::Other => cur.step(ch.len_utf8()),
            TopicPart::None if ch == '/' => {
                // `/` is part of the name iff another topic scalar follows immediately (`#a/` -> topic `a`).
                let mut look = cur;
                look.step(1);
                match look.peek_char() {
                    Some(next) if topic_part(next) != TopicPart::None => cur.step(1),
                    Some(next) => {
                        read_to = look.pos() + next.len_utf8();
                        break;
                    }
                    None => {
                        read_to = look.pos();
                        break;
                    }
                }
            }
            TopicPart::None => {
                read_to = cur.pos() + ch.len_utf8();
                break;
            }
        }
    }

    let end = cur.pos();
    read_to = read_to.max(end);
    if end == name_start || !has_word {
        let can_extend = cur.at_end()
            || (cur.peek() == Some(b'/') && read_to == end + 1 && read_to == cur.limit());
        let miss = if can_extend {
            Miss::Exhausted { read_to }
        } else {
            Miss::Refused { at: read_to }
        };
        return InlineOutcome::Miss(miss);
    }

    // Dialect restriction (`docs/specs/dialect/topics.md` & `construct/topic.rs::end`):
    // reject immediate `#` (`#a#b`) or `://` (`#https://example.com`), and include all
    // inspected suffix lookahead in `read_to` so edits completing `://` or `#` invalidate!
    match cur.peek() {
        Some(b'#') => return InlineOutcome::Miss(Miss::Refused { at: end + 1 }),
        Some(b':') => {
            let mut look = cur;
            look.step(1);
            read_to = read_to.max(look.pos());
            if look.peek() == Some(b'/') {
                look.step(1);
                read_to = read_to.max(look.pos());
                if look.peek() == Some(b'/') {
                    return InlineOutcome::Miss(Miss::Refused { at: look.pos() + 1 });
                }
                if let Some(ch) = look.peek_char() {
                    read_to = read_to.max(look.pos() + ch.len_utf8());
                }
            } else if let Some(ch) = look.peek_char() {
                read_to = read_to.max(look.pos() + ch.len_utf8());
            }
        }
        _ => {}
    }

    probe.emit_delimiter(start..name_start, MarkRole::Open, MarkState::Paired, RuleId::TOPIC_INLINE);
    probe.emit_content(name_start..end, false);
    InlineOutcome::Atom {
        next_pos: end,
        read_to,
        state: ElemState {
            rule: RuleId::TOPIC_INLINE,
            flag: 0,
            word_a: 1,
            word_b: 0,
            aux: u32::MAX,
        },
    }
}

fn lower_topic(view: &LowerView<'_>, _state: ElemState, _children: Vec<Node>) -> Kind {
    Kind::Topic {
        name: view.content_str().to_string(),
    }
}

fn spell_topic(_view: &SpellView<'_>, _slot: u8, value: &str, _closed: bool) -> Option<SpelledText> {
    if !valid_topic_name(value) {
        return None;
    }
    Some(SpelledText {
        text: value.to_string(),
        caret_offset: value.len(),
    })
}

pub const SPEC: ElementSpec = ElementSpec {
    id: RuleId::TOPIC_INLINE,
    name: "topic",
    phase: Phase::InlineLexical,
    feature: Some(Feature::Topics),
    starts: ByteMask::of(b"#"),
    before: &[RuleId::TEXT_POST],
    after: &[RuleId::AUTOLINK],
    requires: &[],
    block: None,
    inline: Some(InlineHooks {
        scan: scan_topic,
        pair: None,
    }),
    semantic: SemanticHooks {
        lower: lower_topic,
        slots: &[SlotSpec::one(15, b"#")],
        spell: Some(spell_topic),
        command: Some(CommandHooks::PREFIX_ATOM),
    },
};
```

**Exact Extensibility Scope & Contract Touchpoints**:
1. **Zero Kernel / Session / LSP Engine Edits (Both Cases)**: Neither `src/kernel/*`,
   `src/session/{driver, tree, scope, index, read, context, command}`, nor
   `packages/markdown-core-lsp/src/{engine, ledger, features}` ever requires
   control-flow edits when adding a construct.
   - An **embedder-registered Rust custom `ElementSpec`**
     (`ProfileBuilder::register_element`) lowering into existing `ast::Kind`s
     (`Code`, `Text`, `Span`, `DirectiveBlock`, etc.) touches **only that single
     `ElementSpec`** (`tests/extensibility.rs`).
2. **Canonical Cross-Platform Dialect Addition Touchpoints**: When extending the
   frozen `43`-kind canonical dialect itself with a brand-new public `ast::Kind`
   and `Feature`, the exact declarative contract touchpoints (enforced in
   lockstep by `check-ast-projections.mjs`, `generate-features.mjs --check`, and
   `tests/element_audit.rs`) are:
   - `src/element/<name>.rs` (`SPEC`) + `&<name>::SPEC` in `src/element/mod.rs::ALL` + `RuleId` in `src/contract.rs`;
   - `docs/specs/canonical-ast.{json,md,dump.md}` + `pnpm generate:node-kinds` (`ast::KindTag`, `RichFormatKind` in LSP derived directly from `KindTag` so LSP holds no separate hand-maintained construct enum!);
   - `docs/specs/features.json` + `pnpm generate:features` + `docs/specs/dialect/<feature>.md` + 4-way toggle fixtures in `specs/profiles/<feature>.txt`;
   - `ast::Kind` + `src/wire.rs` (`MCB4`) + Swift/Kotlin/ES AST decoders.

---

### 2.3 Output-Sensitive Sublinear Local Edits Across Front, Middle, and Tail

#### 2.3.1 Fixed 16-Byte `OrderKey(i64, u64)` + `SumTree` Candidate Sets (`G-PERF-1`)

- **Why `OrderKey` is kept (as a fixed 16-byte `Copy` pair) rather than inventing a separate tag system or dropping order keys**:
  In an `Arc`-shared persistent `SumTree<PieceRecord>` (`Snapshot: Send + Sync`,
  zero parent pointers), `OwnerId`s are allocated monotonically over edit time,
  not in document order. Public `O(log B)` queries such as
  `Snapshot::tile_index_of(owner)` (`editor-integration.md` §2.3),
  `TileTree::tile_at_order_key` (`session/tree.rs:1852`), and `aim_orders`
  (`session/driver.rs:3598`) **require** a monotonic document-order key
  summarized in `TileStats` (`max_order`) so `TileTree` can binary-search from
  root to leaf in `O(log B)` via `RelationIndex::orders` (`OwnerId -> OrderKey`).
  Reusing this single ordering concept avoids introducing a parallel bucket/radix
  system (`AGENTS.md`: fewest independent concepts).
- **Fixing both `G-PERF-1` defects cleanly**:
  1. **Fixed 16-byte `#[derive(Clone, Copy, Eq, Ord, PartialEq, PartialOrd)] pub struct OrderKey { pub head: i64, pub low: u64 }`**:
     - Initial open spaces tiles along `head` by `ORDER_STEP = 1i64 << 24` centered
       at `0`.
     - Open-ended **BOF** insertions (`(None, Some(first))`) step backward by
       `first.head - ORDER_STEP` into negative `i64` space, and open-ended **EOF**
       insertions (`(Some(last), None)`) step forward by `last.head + ORDER_STEP`:
       both support `2^39` (~550 billion) consecutive BOF or EOF insertions in
       **strict worst-case `O(log B)`** without ever bisecting!
     - Interior insertions `(Some(a), Some(b))` bisect the 128-bit interval
       `(a, b)`. If adversarial repeated midpoint bisection (`> 100` consecutive
       halvings at the exact same gap) exhausts `(a, b)`, `TileTree` performs
       local tag-range re-spacing (Bender, Cole, Demaine, Farach-Colton, *ESA
       2002*, Theorem 1, over a 128-bit universe `U = 2^128`) across the minimal
       enclosing dense range of `m` pieces:
       - Because each `PieceRecord` directly owns its `owner: OwnerId`,
         `defs: Arc<[DefRecord]>`, `hosts`, and `large_ticks`, re-spacing those
         `m` pieces updates `TileTree`, `RelationIndex::orders`, `DefSlot`
         trees, and `LargeTickIndex` directly from those `m` pieces **without a
         separate reverse index**, in `O(m log B)` work for that rebalance step.
       - For `B <= 2^32` in a 128-bit tag space (`128 >= 4 log_2 B`), tag-range
         re-spacing yields **amortized `O(log B)`** per interior midpoint
         insertion (`O(log^2 B)` asymptotically as `log B` approaches `128`),
         while open-ended BOF/EOF insertions and all lookups remain **strict
         worst-case `O(log B)`** (`O(1)` 128-bit integer key comparison).
  2. **Order-Aware Persistent `SumTree` inside `DefSlot` (zero cardinality branches)**:
     - Replace flat `Vec`s in `DefSlot` (`session/index.rs:252–253`) with the
       crate's existing persistent balanced `SumTree`:
       `candidates: SumTree<DefCandidate>` ordered by `(OrderKey, u32)` (caching
       the leftmost candidate as `winner` in the root summary) and
       `dependents: SumTree<HostEntry>` ordered by `HostId`.
     - Inserting, updating, or deleting any candidate—including deleting the
       winning definition among `c = Θ(B)` duplicate `[dup]:` definitions—runs
       one uniform `SumTree` split/concat in **strict worst-case `O(log c) <=
       O(log B)`** with **zero** single-candidate branches; reading the winner
       is **`O(1)`** from the root summary.

#### 2.3.2 Separate `ContainerDelta` from `TileDelta` & Updated `A2.1` / `check_part` Contract (`G-PERF-2` & `G8` Closed, `LISTED` Deleted)

- **Exact boundary of `ContainerDelta`**:
  `ContainerDelta` represents changes strictly to an enclosing container's
  inherited `NodeHead.shell` metadata **where every interior piece's own bytes,
  `TapeRec` tokens, and projected `TileNodes::nodes` / `piece` remain
  invariant** (shifted only by `text_edits`).
  Checking `docs/specs/canonical-ast.json` confirms that **all five** previously
  swept shell-only cases satisfy this exact invariance:
  1. `CodeBlock` opener `info` / `attributes` edit (` ```rust ` -> ` ```ts `);
  2. `Callout` opener `variant` / `collapsed` / `attributes` edit;
  3. `List` `tight` flip (`ListItem` holds no `tight` field; only `List` shell changes);
  4. `Table` delimiter alignment-only flip (`:-` -> `-:` with **`columns.len()`
     unchanged**: `TableRow` has only `cells`, and `TableCell` has only
     `content`—neither carries column alignment!);
  5. Standalone `#id#` `AnchorLine` (or trailing `{attrs}`) attaching to or
     detaching from an enclosing `List`, `Callout`, `Table`, or multi-tile
     `Paragraph` (`updated_prior.rule == opener_state.rule`; §2.2.1).

```rust
// packages/markdown-core-rs/src/session/mod.rs

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u8)]
pub enum Cause {
    Text = 1,
    Structure = 2,
    Reference = 4,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TileDelta {
    pub owner: OwnerId,
    pub before: Option<Bounds>,
    pub after: Option<Bounds>,
    /// Sorted, disjoint, non-empty part-aligned `Bounds` inside `after` whose own
    /// read output changed (empty when `after` is `None`; `[after]` when whole tile changed).
    pub touched_parts: Box<[Bounds]>,
    pub causes: Causes,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct EditDiff {
    pub base_revision: Revision,
    pub new_revision: Revision,
    pub text_edits: Vec<CommittedEdit>,
    /// Tiles whose own bytes, tokens, inline/row structure, or resolved reference changed.
    pub tiles: Vec<TileDelta>,
    /// Surviving enclosing containers whose inherited `NodeHead.shell` changed while
    /// interior tiles' own `nodes`, `piece`, and `tokens` stayed invariant (`O(changed_containers)`).
    pub containers: Vec<ContainerDelta>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ContainerDelta {
    pub opener_owner: OwnerId,
    pub bounds: Bounds,
    pub depth: u16,
    pub altered_fields: ShellFields,
}
```

- **Synchronized `A2.1` & `check_part` Diff Contract (`docs/architecture/editor-integration.md` §4.1–§4.2 & `tests/diffs/mod.rs`)**:
  - `Cause::Container` is **deleted** from `Cause` so `EditDiff::tiles` and
    `EditDiff::containers` form an orthogonal, non-overlapping partition:
    - **`A2.1-Tile` (`check_diff`)**: `diff.tiles` is complete and tight for
      **tile-own** changes (`Cause::Text`, `Cause::Structure` comparing
      tile-own `size`, `shape`, innermost cut-leaf state, `nodes`, `piece`, and
      `tokens`, and `Cause::Reference`). Untouched interior tiles whose only
      difference is an inherited enclosing `NodeHead.shell` field are **never**
      listed in `diff.tiles`.
    - **`A2.1-Container` (`check_diff`)**: `diff.containers` is complete and
      tight for surviving enclosing containers: for every surviving tile `T` and
      enclosing depth `d`, `old_path[d].shell != new_path[d].shell` holds **if
      and only if** either `T` is in `diff.tiles` (`Cause::Structure`) or
      `diff.containers` lists `(opener_owner, d)` enclosing `T`.
    - **`check_part` over `touched_parts`**: Every interval of `after \
      touched_parts` partitions cleanly into parts whose **part-local** reading
      (`size`, `shape`, `nodes`, `piece`, `tokens`, `labels`, and cut-leaf head)
      equals its shifted pre-edit reading in `old`.
  - `markdown-core-lsp`'s `Ledger` caches strictly part-own `Facts` (keyed by
    tile `OwnerId` and treap relative byte offsets, splitting/re-filling only
    `delta.touched_parts` in `O(|touched_parts| log P)`), while container-level
    symbol/folding headers update in `O(|diff.containers|)` (`G8` closed).
  - `Finder::sweep`, `LISTED`, and `PER_TILE = 1200` in
    `check-rust-sublinear.mjs` are **completely deleted**.

#### 2.3.3 Wide-Table Alignment, Ordinal-Free Body-Pipe Edits, and Column-Count Semantics (`G-PERF-3`)

1. **Alignment-only edits (`old_cols == new_cols`)**: Emits one `ContainerDelta`
   (`ShellFields::COLUMNS`) in **`O(log B)`** with zero body-row re-reads (§2.3.2).
2. **Ordinal-free `NodeHead` & `O(log B)` Body-Row Pipe (`|`) Edits (`wide-table-body-pipe`)**:
   - **Root conflict resolved (`editor-integration.md` §4.2)**: Just as
     `NodeHead` intentionally omits a `ListItem`'s ordinal index in its `List` so
     inserting one item never invalidates every subsequent item's `NodeHead`,
     **`NodeHead` is made strictly ordinal-free for table rows too**:
     - `NodeHead.offset` is removed from `NodeHead`, and `Kind::Table` inside
       `NodeHead.shell` carries `columns: Vec::new()` (just as `head` and `rows`
       are empty in a shell, preventing `tile_read_in` from copying `40,000`
       `Flow` entries on a `1 KiB` part read and keeping untouched suffix parts
       100% bit-for-bit invariant when `|` is typed earlier in the row!).
     - Consumers that need a cell or part's current `0`-based column index and
       column alignments query `Snapshot::cell_column_at(tile, byte) ->
       Option<u32>` (`O(log P)`) and `Snapshot::part_table_columns(tile, bounds)
       -> Option<(u32, Vec<Flow>)>` (`O(log B + part)`), derived directly from
       `PieceStats.closed_cells` and the delimiter row's pieces (while whole-AST
       `Snapshot::materialize_ast()` continues to populate full
       `Kind::Table { columns, head, rows }` per `canonical-ast.json`).
   - **Exact `touched_parts` under cell-host isolation & GFM excess-cell truncation**:
     Because each `TableCell` is an **independent inline host**, inserting or
     deleting `|` inside piece `p` splits one old cell host into two (or merges
     two adjacent cell hosts into one) while **every untouched sibling cell in
     the row remains an untouched independent inline host**:
     - For normal bounded-width cells (`|Δparts_cell| = 1`, as in
       `wide-table-body-pipe` with `40,000` cells), re-tokenization touches
       **only piece `p`** plus, if `row_cells >= table_cols`, **at most one**
       truncation-boundary piece `p_trunc` located in `O(log P)` via
       `PieceStats.closed_cells`. `TileDelta.touched_parts` holds those `<= 2`
       disjoint part bounds (`[part_p]` or `[part_p, part_trunc]`), so all `~198`
       untouched middle parts satisfy `check_part` identically and both
       `Session::submit_edits` and `Ledger::apply` run in **`O(log B)`**!
     - If a single cell itself spans multiple pieces (`P_cell > 1`) and the
       inserted/deleted `|` severs or joins a multi-piece inline construct inside
       that cell (e.g. `*a ... [20 KiB] ... b*` split after `*a`),
       `Kernel::run_inline_host` propagates output-sensitively through the
       affected old/new cell host(s) (`O(log B + |Δparts_cell|)`), and
       `TileDelta.touched_parts` includes every part of that cell whose
       `TilePart` actually changed (preserving `check_part` unconditionally while
       still skipping all untouched sibling cells in the row).
3. **Header / delimiter column-count changes (`old_cols != new_cols`)**:
   Per GFM §4.10 (`construct/table.rs:47–50`), changing `columns.len()` alters
   every body row's canonical `TableRow.cells` (truncating excess cells or
   padding missing cells with empty `TableCell`s). Consequently, `|Δpieces| =
   Θ(B_table)`: **every body row genuinely changes its projected `TileNodes` and
   is reported in `EditDiff::tiles`** in output-sensitive **`O(log B + B_table)`**
   (gated under the normalized output-sensitive bound in §2.5.2).

#### 2.3.4 One Unified `L2` Inline Cursor & Pairing Engine (`Kernel::run_inline_host`), `SpanAhead`, and Output-Sensitive Cascades (`G-PERF-4`)

1. **Single Pairing & Cursor Algorithm in `L2` (`src/kernel/inline.rs`) — Zero Dual Mechanisms**:
   There is **one and only one** inline lexical & pairing algorithm in the entire
   codebase: `Kernel::run_inline_host` in `L2` (`src/kernel/inline.rs`). Both a
   single-piece heading and a `10,000`-piece paragraph execute this exact same
   function:
   - **Clean DAG boundary via `SpanAhead<'_>` (`SpanOps`)**: `L3` inline elements
     (`raw_inline.rs`, `autolink.rs`, `html_inline.rs`, `formula.rs`,
     `comment.rs`, `bracket.rs`, `attributes.rs`) own 100% of construct syntax
     and call `probe.ahead` (`SpanAhead<'_>`, defined in `L2`) to locate
     multi-piece closers or resource suffixes in `O(log P)`. `L4` (`TileTree` /
     `session::driver`) implements `SpanOps` over persistent `TileStats`
     monoids without encoding any Markdown grammar, and `L2`/`L3` never import
     `L4`.
   - **Honest Output-Sensitive Complexity `O(log B + |Δpieces|)`**:
     Edits confined to `O(1)` changed pieces (typing inside or toggling
     delimiters around a 100 KiB veiled span, or editing inside a `10,000`-line
     paragraph with static unmatched `[` and `*` or `K` nested cross-midpoint
     pairs) touch `|Δpieces| = O(1)` and run in **`O(log B)`**; cascading parity
     flips (`toggle-leading-backtick`, `toggle-leading-emphasis`) do `O(1)` work
     per genuinely changed piece.
2. **Delete `Hull::bond` / `TileRecord::alone` via Mode-Exact Seam-Fusing Closer Monoids**:
   Every piece remains `512..=2048` bytes. `TileTree`'s `SpanAhead`
   implementation composes five associative mode-specific summaries in `O(1)` per
   tree node:
   - **Exact Maximal Backtick-Run Monoid (`TickRunStats`, unrestricted `usize`)**:
     Separates boundary fragments (`all_ticks: bool`, `lead_ticks: u32`,
     `tail_ticks: u32`) from **strictly interior** maximal runs
     (`inner_small: u64` for exact lengths `1..=64`, `inner_max_large: u32` for
     lengths `> 64`): on `combine(L, R)` when `!L.all_ticks && !R.all_ticks`,
     only the newly sealed `seam = L.tail_ticks + R.lead_ticks` enters
     `inner_small` / `inner_max_large`, so unsealed boundary fragments never
     cause false-positive `O(P)` probes, and runs `> 64` use `LargeTickIndex`
     (`SumTree<OrderKey>`) for `O(log B)` lookup at any `usize` length.
   - **Escape-Insensitive Raw & Autolink Closers (`RawUnescapedClose` & `AutolinkClose`)**:
     - `HtmlComment` (`-->`), `HtmlPi` (`?>`), `HtmlCdata` (`]]>`), and
       `Comment` (`%%`) track `(lead_bytes: [u8; 2], tail_bytes: [u8; 2], len:
       u32, inner_found: u8)` to fuse cross-seam closers in `O(1)`.
     - Angle autolinks (`AutolinkAngle`, CommonMark §6.4 /
       `construct/autolink.rs::url_inside`, where `\` is literal in
       `<https://example.com/a\>`) use escape-insensitive `AutolinkClose`
       recording earliest `b'>' | b'<' | b' ' | 0x00..=0x1F | 0x7F` (plus email
       domain class bits).
   - **Escape-Parity & GFM URL-Extent Summaries (`[EscCloseStats; 2]`, `[RawDestStats; 2]`, & `[UrlStats; 2]`)**:
     - For modes where `\` escapes delimiters (`Formula` `$`/`$$`/`\)`,
       `LinkTitle`, `AttrBlock`, and raw link destinations), each piece stores a
       2-state transition indexed by `entry_escaped: bool` tracking
       `exit_odd_backslash: bool`, seam byte fusion (`$`|`$`, `\`|`)`), and for
       `[RawDestStats; 2]` `RESOURCE_DESTINATION_BALANCE_MAX = 32`
       (`util/constant.rs:235`).
     - For GFM protocol (`http://`, `https://`, `ftp://`) and `www.` autolink
       literals—which can span multiple `1 KiB` pieces when an unbroken URL
       exceeds `LEAF_MAX` (`driver.rs::prose_cut` `Fine::Inert`, e.g. `3,000`-byte
       URLs or `www.a.com/(x` || `)`)—`[UrlStats; 2]` summarizes earliest
       whitespace / `<`, earliest unescaped `]`, `(paren_open, paren_close)`
       balance, and trailing `autolink_delim` runs so `SpanOps::find_url_extent`
       resolves `domain_end` and `trail` across pieces in `O(log P)` and records
       cross-piece `read_to` / `leads` dependencies (editing `)` in Piece 1 of
       `www.a.com/(x` || `)` or the char before `www.` in Piece 0 wakes the URL
       atom cleanly!).
3. **Two-Stage Coordinate-Free `BraStack` -> `DelimStack` Pairing (Zero Deferred Closers, Stage-A Protocol/`www.` Literals, Unconditional Idempotent `LinkBarrier`, and Strict `O(log B)` on `*a [` + `b* ` × `K` & `*a` × `K` + `[` + `b*` × `K`)**:
   - **Root structural insight (why unformed `[` must never enter the delimiter stack)**:
     In CommonMark §6.2–§6.3 (`resolve.rs`: `Name::Label` -> `Name::Attention` ->
     `Name::Text`), **attention delimiters (`*`, `_`, `~~`, `~`, `^`, `==`, `++`)
     never affect lexical atoms or bracket matching (`[...](...)`)**; conversely,
     **only actually formed bracket constructs act as scope walls for attention
     delimiters**—unclosed `[` and failed `[...]` are ordinary transparent text!
     Entangling unresolved `[` with delimiter pairing forced closers behind `[`
     into a deferred state (`*a [` + `b* ` × `K` accumulating `K` deferred
     closers and degrading to `O(K log K)` per keystroke!). Separating `Phase::Bracket`
     and `Phase::Delimiter` into two `O(log B + |Δpieces|)` tree-transfer passes
     eliminates deferred closers completely:
     1. **Stage A — Lexical Atoms (Including Protocol/`www.` Literals) & Bracket Pass (`BraState`, `SumTree<BraEntry>`)**:
        - Resumes at earliest text-dirty piece via `ahead.load_bra_state(host)`
          (`O(log P * log K)` prefix `(popped_bras, pushed_bras)` composition)
          and skips untouched subtrees via `ahead.step_kept_bra_subtree`—comparing
          `below`'s 2-bit `(in_label, has_any_bra)` state against
          `S.bra_flow.recorded_bra_ctx` whenever `S.bra_flow.depends_on_bra_ctx`
          is true (**explicitly including when `below` was empty `0b00`**, so
          `see ` || `https://a.com x` invalidates `https://a.com` to plain
          `Text` when `[` is inserted at BOF!).
        - Scans lexical atoms—**explicitly including `http://` / `https://` /
          `ftp://` / `www.` autolink literals and `:` email-prefix claims**
          (`autolink_literal.rs:167, 248, 348`)! Because protocol and `www.`
          literals run in Stage A via `SpanOps::find_url_extent` (honoring
          `!bra_state.in_label()` suppression inside open non-note `[` labels and
          stopping at unescaped `]` whenever `bra_count > 0` inside `^[...`),
          they consume interior `*` / `_` into the URL atom *before* Stage B
          attention pairing (`see https://a.com/*x* y` ->
          `Link("https://a.com/*x")` + `Text("* y")`, `www.a.com/*b* c` ->
          `Link("http://www.a.com/*b")` + `Text("* c")`)!
        - Scans candidate `DelimRun`s—reading each maximal contiguous marker run
          across `RopeCursor` with unrestricted `usize` `PairToken::run_len` and
          `StackDelim::rem_len` (recording right-flank `read_to` so even a
          `65,536`-asterisk run spanning `64` pieces preserves exact repeated
          pairing and rule-of-3 modulo arithmetic without truncation or
          saturation!)—and brackets (`[`, `![`, `[^`, `^[`, `[@` ... `]`),
          skipping hidden `(dest "title")` / `[ref]` / `{attrs}` suffixes on
          `PairVerdict::Paired`.
        - **Unconditional idempotent `LinkBarrier` & exact propagation across
          `Image` / `Span` / `Citation` vs `InlineNote` (`label_end.rs:234–240,
          796–822`)**:
          `has_inner_link = after_bra.stats().has_link_barrier` is passed into
          `call_bracket_pair` (barring `Link` and `Footnote` while keeping
          `Image` `![...](...)`, `Span` `[...]{attrs}`, `Citation` `[@...]`, and
          `InlineNote` `^[...]` eligible). Whenever `PairVerdict::Paired`
          succeeds, Stage A pushes idempotent `BraEntry::LinkBarrier`
          (`LinkBarrier * LinkBarrier = LinkBarrier`, keeping `|entries| <= 1`
          across `10,000` consecutive links!) onto `before_bra` **if and only if**
          `self.is_link_rule(state.rule) || (!self.is_inline_note_rule(open.rule) && has_inner_link)`:
          - Completely independent of `below` (`Z [x` || `](u)` || `](v)` -> BOF
            `[` insert `[Z [x](u)](v)` prevents nested links, while `[a [b](c)]
            [d](e)` leaves `after_bra` empty for `[d` so `[d](e)` forms `Link`!);
          - Propagates inner link deactivation past `Image`, `Span`, and
            `Citation` (`[![a [b](c)](d)](e)` and `[outer [[b](c)]{.cls}](e)`
            leave outer `[` literal!) while stopping at `InlineNote`
            (`[x ^[a [b](c)]](e)` allows the outer `Link`!).
        - Records `FormedBracket` scope markers **only** on actually paired
          brackets (via `CrossMate` for cross-piece brackets, marking only pieces
          whose lexical items or `FormedBracket` endpoints changed as dirty for
          Stage B).
     2. **Stage B — Confirmed-Scope Online Attention Pass (`DelimState`, `SumTree<DelimEntry>` — Zero Deferred Closers!)**:
        - Replays cached `DelimRun`s + confirmed `FormedBracket` boundaries from
          the earliest Stage-B-dirty piece, skipping untouched subtrees via
          `ahead.step_kept_delim_subtree` (`O(log K)` `Arc::ptr_eq` + structural
          match on `S.popped_delims`,
          `!can_pair_delim_masks(below.top_open_mask, S.exposed_delim_close_mask)`,
          **and** `!can_pair_word_masks(below.top_word_open_mask, S.exposed_word_close_mask)`).
        - `ScopeFloor` is pushed **only** at a confirmed cross-piece
          `FormedScopeOpen` (resetting `DelimStats.top_open_mask` and
          `top_word_open_mask` to `0`) and popped via `split_last_scope_floor` at
          its `FormedScopeClose` (discarding any unclosed inner `Delim`s);
          same-piece `FormedBracket`s pair their interior `DelimRun`s on an
          isolated local stack, and visible whitespace pushes idempotent
          `WordBreak` (`WordBreak * WordBreak = WordBreak`) to bound
          `Inner::Word` (`~` / `^`).
        - Because unclosed `[` and failed `[...]` are **absent** from Stage B,
          **every `can_close` delimiter pairs or drops immediately online** above
          `top_scope_floor` in `O(log K)` with **zero** deferred closers and
          **zero** host-end settlement loops:
          - `_a [*b_ c*` & `_a [*b_ c*]`: `[` unformed -> `b_` pairs online with
            `_a` and evicts `*b` -> `<em>a [*b</em> c*...`!
          - `*x [a*b* c]`: `[...]` unformed -> `a*b` closes `*x` online ->
            `<em>x [a</em>b* c]`!
          - `_a [*b_ c*](/url)` & `*x [a*b* c](/url)`: `[...](/url)` formed ->
            isolated inside `ScopeFloor`!
          - `deferred-closers-single` (`*a [` + `b* ` × `K`, with or without
            `]`): `[` unformed -> first `b*` pairs online with `*a`, emptying
            `DelimStack` (`top_open_mask = 0`), so `step_kept_delim_subtree`
            skips all `K - 1` trailing pieces in **`O(log B)`** across BOF,
            midpoint, and EOF edits (and appending/deleting `](/url)` at EOF
            touches only `3` pieces in **`O(log B)`**)!
          - `deferred-closers-nested` (`*a ` × `K` + `[ ` + `b* ` × `K`): `[`
            unformed -> `(popped_delims, pushed_delims)` + `CrossMate` reuse skips
            untouched subtrees in **`O(log B)`** across BOF, midpoint, and EOF!
     3. **Stage C — Decoded `EmailStats`-Bounded Email `PostText` (`scan_touched_emails`, Strict `O(log B)`)**:
        - **Computed over decoded `{Text, Escape, CharRef}` atoms (`autolink_literal.rs:724–736, 799–814`)**:
          Each piece's `EmailStats` (`all_email_chars`, `lead_email_len`,
          `tail_email_len`, `lead_has_at`, `tail_has_at`, `has_at`) summarizes
          the **decoded** post-Stage-B text stream (decoding `\x` -> `x` and
          `&#64;` / `&#x40;` -> `@` while preserving whole-atom source span
          boundaries, so `a&#64;b.c` and `a\@b.c` set `has_at = true` and emit
          `mailto:a@b.c` identically to `specs/fixtures/regression.txt`!).
        - `scan_touched_emails` inspects **only** pieces touched in Stage A or B
          (plus `EmailStats.has_at` pieces whose enclosing `Link` status flipped
          when a cross-piece `Link` formed or broke, pruned via `TileTree` in
          `O(log P)` per `@`-bearing piece):
          - Interior decoded email-char runs of a touched piece are scanned
            locally only when `run_has_at` is true.
          - Seam-touching boundary runs query `TileTree`'s associative
            `EmailStats` in **`O(log P)`** to locate the enclosing unbroken
            decoded email-char word `[word_start .. word_end)` and expand across
            the seam **if and only if** `word_has_at` holds in old or new
            state—so both a `10,000`-line plain-text paragraph
            (`long-paragraph-with-email`) and a `50 KiB` unbroken `@`-free word
            (`long-unbroken-word-no-at`) visit **zero** untouched neighbor pieces
            and run in **`O(log B)`**, while `user` || `@example.com` and `a` ||
            `&#64;b.c` fuse and update spanned seam pieces cleanly!

```rust
// packages/markdown-core-rs/src/kernel/inline.rs (unified two-stage L2 inline engine)

impl Kernel<'_> {
    /// Splits `bra_state.entries` at the rightmost `BraEntry::Bra` in `O(log K)`,
    /// returning `(before_bra, open, after_bra, has_inner_link)`.
    fn pop_last_bracket(&mut self) -> Option<(SumTree<BraEntry>, StackBra, SumTree<BraEntry>, bool)> {
        let (before_bra, open, after_bra) = self.bra_state.entries.split_last_bra()?;
        let has_inner_link = after_bra.stats().has_link_barrier;
        Some((before_bra, open, after_bra, has_inner_link))
    }

    pub fn run_inline_host(&mut self, host: Bounds, in_cell: bool, ahead: SpanAhead<'_>) {
        // Stage A: lexical atoms (including cross-piece `http://`/`https://`/`ftp://`/`www.` URLs)
        // + bracket resolution (`SumTree<BraEntry>`).
        let (bra_start, entry_bras) = ahead.load_bra_state(host);
        self.bra_state = entry_bras;
        let mut delim_start = bra_start;
        let mut cur = self.text.cursor_in(Bounds::new(bra_start, host.end));

        while !cur.at_end() {
            if let Some(next_pos) = ahead.step_kept_bra_subtree(cur.pos(), host.end, &mut self.bra_state) {
                cur.advance_to(next_pos);
                continue;
            }
            match self.scan_next_lex_or_bra(&mut cur, host, in_cell, ahead) {
                LexStep::AtomOrDelimRun { next_pos } => cur.advance_to(next_pos),
                LexStep::BracketStart { piece_owner, local_ord, next_pos, rule, token } => {
                    self.bra_state.entries.push(BraEntry::Bra(StackBra {
                        piece_owner,
                        local_ord,
                        rule,
                        token,
                    }));
                    cur.advance_to(next_pos);
                }
                LexStep::BracketClose { close_pos, close_end, close_tok } => {
                    let Some((mut before_bra, open, after_bra, has_inner_link)) = self.pop_last_bracket() else {
                        cur.advance_to(close_end);
                        continue;
                    };
                    match self.call_bracket_pair(&open, has_inner_link, close_pos, close_end, close_tok, ahead) {
                        PairVerdict::Paired { state, suffix_end, .. } => {
                            // Unconditional idempotent `LinkBarrier` (`L * L = L`), zero `below` dependency!
                            // Propagates inner `LinkBarrier` past `Image`/`Span`/`Citation` (`[![a [b](c)](d)](e)`),
                            // stopping only at `InlineNote` (`^[...]`, `label_end.rs:815-820`)!
                            if self.is_link_rule(state.rule)
                                || (!self.is_inline_note_rule(open.rule) && has_inner_link)
                            {
                                before_bra.push_idempotent_link_barrier();
                            }
                            self.bra_state.entries = before_bra;
                            let resume_at = suffix_end.unwrap_or(close_end);
                            delim_start = delim_start.min(self.record_formed_bracket(&open, resume_at, state));
                            cur.advance_to(resume_at);
                            continue;
                        }
                        PairVerdict::Unresolved { probed_def, label_bounds } => {
                            self.note_unresolved_ref(probed_def, label_bounds);
                        }
                        PairVerdict::Pass => {}
                    }
                    // Unformed `[` is plain text for Stage B; `concat_bra` preserves idempotent `LinkBarrier`.
                    self.bra_state.entries = before_bra.concat_bra(&after_bra);
                    cur.advance_to(close_end);
                }
            }
        }
        delim_start = delim_start.min(self.detach_stale_cross_brackets());

        // Stage B: online attention pairing over confirmed `FormedBracket` scopes (`SumTree<DelimEntry>`,
        // ZERO deferred closers!) + Stage C `EmailStats`-bounded email scan on touched pieces only.
        self.delim_state = ahead.load_delim_state(host, delim_start);
        let mut pos = delim_start;
        while pos < host.end {
            if let Some(next_pos) = ahead.step_kept_delim_subtree(pos, host.end, &mut self.delim_state) {
                pos = next_pos;
                continue;
            }
            pos = self.pair_piece_delims(pos, host.end);
        }
        self.detach_stale_cross_delims();
        self.scan_touched_emails(host);
    }
}
```

#### 2.3.5 Complete Affected-Line `eof_closer_mask` & Substring Closer Coverage (`G-PERF-5`)

- **Complete post-edit line evaluation (never raw inserted text alone)**:
  Appending `` ` `` to `` `` `` (or `-` to `---\na: 1\n--`), or deleting `x`
  from `` ``x` `` (or `x---`), completes a closing line using existing neighbor
  bytes. Therefore, for every `CommittedEdit { new_range, .. }` (including pure
  deletions where `new_range.is_empty()`), the driver expands `new_range` in
  `new_text` to **complete post-edit lines**
  `[new_text.line_start_at(new_range.start) .. new_text.line_end_at(new_range.end)]`
  in `O(log N)` and queries `new_text.closer_mask(full_line_bounds)`.
- **Complete 11-Bit Sound Over-Approximation `CloserMask` in `TextStats`**:
  `TextStats` (`src/text.rs`, with 9-byte leaf-boundary prefix/suffix fusion so
  mid-line HTML closing tags split across `TextLeaf` chunks are never missed!)
  maintains a `u16` `CloserMask` covering **every** unclosed-to-EOF block
  construct in the dialect:
  1. `FENCE_BACKTICK` (line contains `>= 3` `` ` ``)
  2. `FENCE_TILDE` (line contains `>= 3` `~`)
  3. `FENCE_COLON` (line contains `>= 3` `:` for `DirectiveContainer`)
  4. `FORMULA_CLOSE` (line contains `$$` or `\]` for `FormulaBlock`)
  5. `FRONT_RULE` (line is `---` or `...` for `Frontmatter`)
  6. `COMMENT_PERCENT` (line contains `%%` for `Comment` block)
  7. `HTML_COMMENT_END` (substring `-->` anywhere)
  8. `HTML_PI_END` (substring `?>` anywhere)
  9. `HTML_CDATA_END` (substring `]]>` anywhere)
  10. `HTML_RAW_TAG_END` (case-insensitive substring `</script`, `</pre`,
      `</style`, or `</textarea` for HTML flow type 1)
  11. `BLANK_LINE` (for HTML flow types 6 & 7 and blank-terminated blocks)
  Because `CloserMask` is a **sound superset** of every block closer grammar, a
  `0` intersection `(tile_tree.eof_closer_mask & affected_lines_mask) == 0` is
  guaranteed to have zero missed wakeups, while a non-zero hit wakes only the
  matching opener tile(s) to run their exact `BlockHooks::cont` verification.

---

### 2.4 Full-Featured LSP and "LSP as Source of Command" Blueprint

#### 2.4.1 Core `L5` Reader Consolidation (`Snapshot` Additions Closing `G3–G8` and `G-LSP-6`)

One single-pass `TapeWalker` in `src/session/read.rs` replaces both
`ScopeDriver` (`session/drive.rs`) and `Reader`'s secondary event walk:

```rust
// packages/markdown-core-rs/src/session/mod.rs (public L5 reader surface)

impl Snapshot {
    /// Single-walk reader returning ordinal-free AST heads, complete nodes, lossless tokens,
    /// exact cross-piece `WholeConstruct` bounds meeting `bounds`, and syntax flags (`O(log B + part)`).
    pub fn tile_read_in(&self, tile: usize, bounds: Bounds) -> Option<TilePart>;

    /// On-demand `0`-based column index and slice of `Flow` alignments for cells in `bounds`
    /// (`O(log B + part)` from `PieceStats.closed_cells`, keeping cached `TilePart`s ordinal-free).
    pub fn cell_column_at(&self, tile: usize, byte: usize) -> Option<u32>;
    pub fn part_table_columns(&self, tile: usize, bounds: Bounds) -> Option<(u32, Vec<crate::ast::Flow>)>;

    /// Universal intra-document declaration & usage lookup covering link references,
    /// footnotes (`G3`), heading anchors (`#slug` & `{#id}`), `#block-id#`, and `@specimen`.
    pub fn resolve_dest(&self, key: &DestKey) -> Option<ResolvedDest>;

    /// Exact cursor syntactic context (`O(log B + piece)` directly from `TapeRec` open frames
    /// and `MarkState::Unclosed` delimiters—no `O(p)` prefix reparse).
    pub fn context_at(&self, byte: usize) -> CursorContext;

    /// Grammar-verified value serializer for completion & rename in `slot`.
    pub fn spell_slot(&self, slot: &ActiveSlot, value: &str) -> Option<SpelledEdit>;

    /// Read declarative rich-text span patches and syntax-to-format transition events
    /// across `diff` (`O(changed_pieces + log B)`).
    pub fn read_rich_delta(&self, prior: &Snapshot, diff: &EditDiff) -> RichDelta;

    /// Plan grammar-verified source `Edit`s for an outbound rich-editor formatting/structural action.
    pub fn plan_command(&self, req: &RichCommandReq) -> Result<EditPlan, CommandFault>;

    /// Canonical AST-preserving Markdown serializer for document or range formatting.
    pub fn format_markdown(&self, range: Option<Bounds>) -> String;
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct WholeConstruct {
    pub owner: OwnerId,
    pub rule: RuleId,
    pub kind_tag: crate::ast::KindTag,
    pub full_bounds: Bounds,
    pub content_bounds: Option<Bounds>,
    pub open_mark: Option<Bounds>,
    pub close_mark: Option<Bounds>,
    pub state: crate::contract::MarkState,
    pub meta: RichMeta,
}
```

#### 2.4.2 "LSP as Source of Command" — Single Source of Truth & Non-Monotonicity Contract

1. **Source-of-Truth Invariant**:
   - Inside `LspEngine`, **the canonical Markdown text buffer is the sole,
     unconditional source of truth**. Every outbound command (`toggle`,
     `wrapLink`, `block.set`, `edit.enter`, `rename`) reads and mutates that
     Markdown source via `WorkspaceEdit`.
   - **Primary Rich-Editor Integration (Live-Preview / Hybrid Model)**: The host
     keeps the Markdown text synchronized with `LspEngine` via `didChange` and
     consumes `PublishRichFormattingParams.patches` (`Vec<RichPatch>`) as a
     **declarative, idempotent view** over the source: hiding or dimming
     `open_delimiter` / `close_delimiter` ranges when the caret leaves
     `full_range` and rendering `content_range` with rich typography (`Emphasis`,
     `Strong`, `Heading`, `Callout`, `TaskItem`, etc.).
   - **Non-Monotonic Typing (`**ABC*` -> `**ABC**`, remote `[id]:` definitions)**:
     Because `patches` replaces the rich-span tree of each touched tile/part from
     the current `Snapshot`, non-monotonic CommonMark transitions (`*ABC`
     unclosed -> `**ABC*` `Literal("*") + Emphasis("ABC")` -> `**ABC**`
     `Strong("ABC")`, or adding `[id]: /url` at line 500 turning `[id]` at line 1
     into `Link`) converge **automatically and without drift**!
   - **Discrete `RichFormatCommand`s & `CommandStability`**:
     Discrete transition events (`commands: Vec<RichFormatCommand>`) carry an
     explicit `stability: CommandStability` enum:
     - `Provisional`: construct formed (`Unclosed -> Paired`), but an immediately
       adjacent unconsumed delimiter run remains open (e.g. `**ABC*`, where byte
       `0..1` `*` is still `Unclosed` next to `1..5` `*ABC*`) or another character
       on the same token could widen the opener/closer run.
     - `BoundaryCommitted`: construct formed with zero adjacent unclosed marker
       runs (e.g. `*ABC*` followed by space/punctuation, `**ABC**`, `# ` heading
       prefix, `- [ ] ` task prefix, ```` ```rust\n ````).
     - `strip_delimiter_edits` on `BoundaryCommitted` commands is provided
       **exclusively** for transient per-cell "input-rule" hosts (such as an
       out-of-band `NSAttributedString` rich-text cell that feeds one paragraph
       into `LspEngine` strictly to recognize Markdown input shortcuts and then
       commits rich attributes into its own non-Markdown document store, closing
       or resetting the transient buffer afterward). A host using `LspEngine` as
       its persistent document model **must not** strip delimiters from the
       synchronized Markdown source.

```rust
// packages/markdown-core-lsp/src/rich.rs

use serde::{Deserialize, Serialize};
use crate::position::{LspRange, LspTextEdit};

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum RichMarkState {
    Paired,
    Unclosed,
    Unmatched,
    Unresolved,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum CommandStability {
    Provisional,
    BoundaryCommitted,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PublishRichFormattingParams {
    pub uri: String,
    pub version: i64,
    /// Declarative rich-span tree replacements for touched ranges (handles all non-monotonicity).
    pub patches: Vec<RichPatch>,
    /// Discrete command transitions emitted on `Unclosed -> Paired` / prefix formation.
    pub commands: Vec<RichFormatCommand>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RichPatch {
    pub range: LspRange,
    pub nodes: Vec<RichSpanNode>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RichSpanNode {
    /// Derived directly from `markdown_core::ast::KindTag` so LSP holds no drifting enum.
    pub kind: String,
    pub full_range: LspRange,
    pub content_range: Option<LspRange>,
    pub open_delimiter: Option<DelimiterSpan>,
    pub close_delimiter: Option<DelimiterSpan>,
    pub mark_state: RichMarkState,
    pub display_text: Option<String>,
    pub props: RichProps,
    pub children: Vec<RichSpanNode>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "camelCase")]
pub enum RichFormatCommand {
    ApplyInlineFormat {
        kind: String,
        stability: CommandStability,
        full_range: LspRange,
        content_range: LspRange,
        content_text: String,
        open_delimiter: DelimiterSpan,
        close_delimiter: Option<DelimiterSpan>,
        props: RichProps,
        /// For transient out-of-band rich-attribute input-rule hosts only.
        strip_delimiter_edits: Vec<LspTextEdit>,
    },
    ApplyBlockFormat {
        kind: String,
        stability: CommandStability,
        block_range: LspRange,
        content_range: Option<LspRange>,
        prefix_delimiter: DelimiterSpan,
        props: RichProps,
        strip_prefix_edits: Vec<LspTextEdit>,
    },
    RevertFormat {
        previous_kind: String,
        affected_range: LspRange,
    },
}
```

##### Trace: Non-Monotonic Typing `*ABC*` and `**ABC*` -> `**ABC**`

| Buffer Text | `TapeRec` Structure | `patches` (Declarative Source-of-Truth View) | `commands` (`stability`) |
| --- | --- | --- | --- |
| `*ABC` | `Delimiter(Open, Unclosed, 0..1)` + `Content(1..4)` | `[Pending(Emphasis, 0:0..0:1, Unclosed), Text(0:1..0:4)]` | `[]` |
| `*ABC*` | `Enter(Emphasis, 0..5)` (`*` `0..1`, `"ABC"` `1..4`, `*` `4..5`) | `[Emphasis { full: 0:0..0:5, content: 0:1..0:4, open: 0:0..0:1, close: 0:4..0:5, Paired }]` | `[ApplyInlineFormat { kind: "emphasis", stability: BoundaryCommitted, content_text: "ABC", .. }]` |
| `**ABC*` | `Delimiter(Open, Unclosed, 0..1)` + `Enter(Emphasis, 1..6)` | `[Pending(Emphasis, 0:0..0:1, Unclosed), Emphasis { full: 0:1..0:6, content: 0:2..0:5, Paired }]` | `[ApplyInlineFormat { kind: "emphasis", stability: Provisional, .. }]` *(adjacent `0..1` `*` still `Unclosed`!)* |
| `**ABC**` | `Enter(Strong, 0..7)` (`**` `0..2`, `"ABC"` `2..5`, `**` `5..7`) | `[Strong { full: 0:0..0:7, content: 0:2..0:5, open: 0:0..0:2, close: 0:5..0:7, Paired }]` | `[RevertFormat { previous_kind: "emphasis", .. }, ApplyInlineFormat { kind: "strong", stability: BoundaryCommitted, content_text: "ABC", .. }]` |

##### Outbound Rich-Editor Commands (`workspace/executeCommand`)

| Command Identifier | Arguments | Grammar-Verified Behavior (`Snapshot::plan_command` + `ElementSpec::command`) |
| --- | --- | --- |
| `markdownCore.format.toggle` | `{ uri, range, format, props? }` | Toggles `emphasis`, `strong`, `strikethrough`, `mark`, `insertion`, `superscript`, `subscript`, `code`, `formula`, or `span` over `range`; selects `*` vs `_` when nested adjacent to punctuation (`*(_foo_)*`), splits across blocks, upgrades backtick fence length around inner `` ` ``, and verifies via dry-run parse that the target `ast::Kind` forms. |
| `markdownCore.format.wrapLink` | `{ uri, range, destination, title?, kind }` | Wraps or updates `Link`, `Embed`, `CrossLink`, or `Footnote` reference using `ElementSpec::spell`. |
| `markdownCore.block.set` | `{ uri, range, blockKind, props? }` | Converts or toggles `paragraph`, `heading` (`1..=6`), `blockQuote`, `callout`, `bulletList`, `orderedList`, `taskList`, `codeBlock`, `formulaBlock`, `directiveBlock`. |
| `markdownCore.task.toggle` | `{ uri, position, nextStatus? }` | Cycles or sets task marker (`[ ]` <-> `[x]` / `[-]` / `[/]`) at the enclosing `ListItem` in `O(log B)`. |
| `markdownCore.edit.enter` | `{ uri, position, shift? }` | Computes `Enter` continuation prefixes (`>`, callouts, bullet/incremented ordered lists, `- [ ] `) or empty-item container breakout; also backs `textDocument/onTypeFormatting` (`ch = "\n"`). |
| `markdownCore.edit.indent` | `{ uri, range, direction }` | Indents/outdents list items or blockquotes while renumbering ordered peers and preserving tab stops. |
| `markdownCore.table.mutate` | `{ uri, position, op }` | `insertRowAbove`, `insertRowBelow`, `deleteRow`, `insertColumnLeft`, `insertColumnRight`, `deleteColumn`, `setColumnAlign`, `nextCell`, `prevCell`. |

#### 2.4.3 Incremental `O(log B + piece)` Cursor `Context`, 14+ `Slot`s, and Completion

`Snapshot::context_at(byte)` reads enclosing open containers from `TileTree`
(`path: Vec<NodeHead>`) and scans the single `PieceRecord`'s `TapeRec`s at
`byte` (`O(log B + piece)`, no `O(p)` prefix reparse):
- Finished constructs (`Enter..Exit`) holding `byte` in a field emit `ActiveSlot`
  with `closed: true`;
- `MarkState::Unclosed` / `MarkState::Unresolved` openers before `byte` (outside
  opaque finished `Code`, `Formula`, `Comment`, `Autolink`, or `Html` spans)
  invoke `ElementSpec::semantic.slots` to emit `ActiveSlot` with `closed: false`.
- `Snapshot::spell_slot` serializes every completion candidate via
  `ElementSpec::semantic.spell`, appending closing delimiters when `!slot.closed`
  and verifying round-trip parse validity.

#### 2.4.4 Full LSP 3.17 Feature Matrix & Seam-Exact Incremental Caches (`G-LSP-5`)

| LSP 3.17 Capability | Backing `Snapshot` / `DocState` Mechanism | Asymptotic Complexity |
| --- | --- | --- |
| `didOpen` / `didChange` | `Session::open` / `Session::submit_edits` + `DocState::apply(&diff)` + `publishDiagnostics` + `publishRichFormatting` | `O(log N + touched_pieces)` per edit |
| `semanticTokens/{full, full/delta, range}` | Order-aware persistent `SumTree<PieceTokenSlice>` in `DocState`: each non-empty piece stores `head_token` (piece-relative offset/len/type/modifiers), `tail_token_rel` (piece-relative offset of its last emitted token), and `interior_u32s: Arc<[u32]>` (tokens `1..m` encoded strictly relative to the preceding token *within the same piece*, invariant under external edits), with subtree summary `{ emitted_u32s, non_empty_pieces }`. On `full/delta`, for each dirty interval (including edits or deletions in **tokenless** pieces), `DocState` locates via `non_empty_pieces > 0` in `O(log B)` both `P_pred` and the **first untouched successor non-empty piece `P_succ`**, recomputing touched pieces plus `P_succ`'s 5-`u32` seam header relative to the new preceding token while reusing `P_succ.interior_u32s` untouched. Standard LSP `SemanticTokenTypes` legend. | `full/delta`: **`O((1 + |intervals|) log N + changed_pieces)`**; `range`: `O(log B + range)` |
| `textDocument/completion` & `resolve` | `Snapshot::context_at` + `Snapshot::spell_slot` + `DocState` declaration index + host-fed workspace/bibliography index | `O(log B + piece + candidates)` |
| `definition`, `declaration`, `references` | `Snapshot::resolve_dest` + `DocState` symbol tables across all 7 namespaces: `[ref]`, `[^footnote]`, `#heading-anchor` / `{#id}`, `#block-id#`, `[[CrossLink#Heading^block]]`, `[@cite]` / `(@specimen)`, `#topic` | `definition`: `O(log B + piece)`; `references`: `O(U log B)` |
| `prepareRename` & `rename` | Resolves symbol across all 7 namespaces, validates new spelling via `ElementSpec::spell` at every usage site, returns atomic `WorkspaceEdit` | `O(U log B)` |
| `documentLink` & `hover` | Covers `#anchor`, `[[CrossLink]]`, external/relative URIs, footnote body previews, heading section previews, reference targets, citations, and callout/code metadata | `O(log B + piece)` (`hover`), `O(L log B)` (`documentLink`) |
| `documentSymbol` & `workspace/symbol` | Hierarchical outline (`Metadata`, `Heading`, `Callout`, `CodeBlock`, `FormulaBlock`, `DirectiveBlock`, `Table`, `Reference`, `Footnote`) + workspace symbol index | `O(S log B)` |
| `codeAction` & `executeCommand` | Quick fixes for every diagnostic code + §2.4.2 rich formatting & structural refactorings | `O(log B + piece)` |
| `onTypeFormatting`, `formatting`, `rangeFormatting` | `onTypeFormatting` (`\n` `Enter` continuation/breakout + command closers); `formatting` / `rangeFormatting` (`Snapshot::format_markdown` canonical AST writer) | `onType`: `O(log B + piece)`; `range`: `O(range)` |
| `selectionRange`, `inlayHint`, `codeLens`, `foldingRange`, `callHierarchy` | Syntactic `Token -> Content -> Construct -> Block -> Container -> Section -> Document` selection chain, `[ref]` URL hints, reference/backlink lenses, cross-link hierarchy | `selectionRange`: `O(log B + piece)` |
| `textDocument/diagnostic` & `publishDiagnostics` | `TileFlag`s + cross-reference checks (`unresolved-reference`, `unresolved-footnote`, `broken-anchor`, `duplicate-id`, `unused-definition`, `unclosed-fence`, `unclosed-delimiter`, `unmatched-delimiter`) | `O(F log B)` |
| Coordinates (`utf-8`, `utf-16`, `utf-32`) | `Unit::Utf32` (`G4`) and `SourceText::line_end` (`G6`) in `src/text.rs`; `Feature::name` / `from_name` (`G5`) generated from `docs/specs/features.json` | `O(log N)` |

#### 2.4.5 Zero-I/O Cross-Platform `LspEngine` & Platform Packages (`G-LSP-3`)

- **Core `LspEngine` (`packages/markdown-core-lsp/src/engine.rs`)**: Zero
  `std::fs`, network, or stdio I/O; workspace peer summaries fed via
  `markdownCore/didIndexWorkspaceFiles` / `workspace/didChangeWatchedFiles`;
  `Snapshot` cloning supports off-thread concurrent read requests.
- **Thin Stdio CLI (`packages/markdown-core-lsp/src/main.rs` + `transport.rs`)**:
  ~60-line `Content-Length` stdio loop driving `LspEngine`.
- **C ABI & WASM Bridge (`packages/markdown-core-lsp/include/markdown_core_lsp.h`)**:
  `markdown_core_lsp_{open, close, send, take_outbound, alloc, free}` wrapped
  idiomatically by Swift (`MarkdownCoreLSP`), Kotlin Multiplatform
  (`com.nouprax.markdown.core.lsp`), and ECMAScript
  (`@nouprax/es-markdown-core/lsp`).

---

### 2.5 Complete File/Symbol Disposition Map and Mechanical Verification Gates

#### 2.5.1 Complete Disposition of Legacy and Modified Modules

| Current Path / Symbol | Target Disposition | Replacement / Rationale |
| --- | --- | --- |
| `src/session/text.rs` & `src/session/sum.rs` | **Promote to top-level `src/text.rs` & `src/sum.rs` (`L1`)** (`session` retains `pub use crate::text::{SourceText, TextEdit, Unit}`) | Aligns physical namespaces 1-to-1 with `L1` so `L2` (`kernel/*`) and `L3` (`element/*`) forbid `crate::session::*` with zero exceptions while preserving public crate paths. |
| `src/oracle.rs` + frozen pre-rewrite batch parser | **Isolate to `packages/markdown-core-oracle` (`[dev-dependencies]` only, `publish = false`)** | Removed from production `markdown-core` library/FFI/WASM binaries, **preserved 100%** as the independent three-way differential test & fuzz oracle (`incremental == fresh_open == baseline_parse`). |
| `src/parser.rs`, `src/subtokenize.rs`, `src/resolve.rs`, `src/state.rs`, `src/choice.rs`, `src/tokenizer.rs`, `src/event.rs`, `src/ahead.rs`, `src/construct/*` | **Delete from `packages/markdown-core-rs/src/`** | Replaced by `src/contract.rs` (`L0`), `src/kernel/*` (`L2`), and `src/element/*` (`L3`). |
| `markdown_core::events` (`src/lib.rs:43–72`) & `--events` flag in `src/bin/markdown-core.rs` | **Delete** | Zero external callers across `packages/`, `scripts/`, or `specs/`; depended on `parser::parse` and `event::Event`. |
| `src/dump.rs` & `markdown-core [--batch] FILE` (`src/bin/markdown-core.rs`) | **Retain** | Public canonical ASCII dump contract (`docs/specs/canonical-ast-dump.md`), operating purely on `&ast::Node` and `markdown_core::parse`. |
| `src/to_ast.rs` (`Compiler` `L80–2780` + `compile_tile_items` `L2783–3928`) & `driver::resolve_nested_links` | **Delete** | Replaced by `ElementSpec::semantic.lower` invoked by the single-pass `TapeWalker` in `src/session/read.rs`. |
| `src/session/drive.rs` (`ScopeDriver` second `TileItem` state machine), `NodeHead.offset`, & `tree::{TileItem, OpenHead, CloseTail, TileNode, clone_shifted}` | **Delete `session/drive.rs`, `NodeHead.offset`, & `TileItem` algebra** (`tests/modules.rs`, `tests/diffs/mod.rs`, `tests/checks/mod.rs`, bindings updated in lockstep) | Consolidated into **one** single-pass `TapeWalker` in `src/session/read.rs` producing ordinal-free `TilePart`s + on-demand `Snapshot::{cell_column_at, part_table_columns}`. |
| `src/session/scope.rs` | **Retain & adapt to `TapeRec`** | Continues to own associative `TileTree` monoid views (`Bytes`, `Depths`, `Blocks`, `Peers` + `PeerTail`, `RowCells`, `TickRunStats`, `RawUnescapedClose`, `AutolinkClose`, `[EscCloseStats; 2]`, `[RawDestStats; 2]`). |
| `DialectProfile::rules_in` (`src/session/profile.rs:352`, tested by `tests/freeze.rs:51`) | **Retain, backed by live `PhaseTable`** | Returns the exact topological rule sequence compiled into `PhaseTable` and executed by `Kernel`, so `tests/freeze.rs` guards live execution order. |
| `TileRecord::{block_events, rel_items, alone}` & `InlineData::sub_events` & `Hull::bond` | **Delete** | Replaced by `PieceRecord { tape: Arc<[TapeRec]>, aux: Arc<TapeAux>, ... }` + `SpanAhead` seam-fusing closer monoids (§2.3.4). |
| `OrderKey(Vec<u64>)` & flat `DefSlot::{candidates, dependents}: Vec<...>` (`session/index.rs`) | **Replace in place** | Fixed 16-byte `Copy` `OrderKey { head: i64, low: u64 }` + `SumTree`-backed `DefSlot` (`O(log c)` worst-case duplicate updates, zero cardinality branches; §2.3.1). |
| `Finder::sweep` (`O(B_container)`), `Cause::Container`, single-range `TileDelta.touched`, `PER_TILE = 1200` / `LISTED` in `check-rust-sublinear.mjs`, and `G8` exception in `markdown-core-lsp/tests/locality.rs` | **Delete / upgrade** (`tests/diffs/mod.rs` A2.1 & `check_part` updated in lockstep) | Replaced by `EditDiff::containers: Vec<ContainerDelta>` (`O(changed_containers)`), `TileDelta::touched_parts: Box<[Bounds]>`, and synchronized `A2.1-Tile` + `A2.1-Container` + `check_part` contracts (§2.3.2–§2.3.3). |
| Manual share stitchers in `markdown-core-lsp` (`facts::whole`, token-probing, `features::joins`, `features::label_at`) | **Delete** | Replaced by `Snapshot::tile_read_in` (`TilePart` with core-computed `WholeConstruct` bounds; §2.4.1). |

#### 2.5.2 Mechanical CI Gates Protecting the Target Invariants

1. **Acyclic Tier & Element Isolation Gate (`tests/modules.rs` `FORBIDDEN` + `compile_size` assertions)**:
   - Enforces the exact 8-tier DAG of §2.1: `{ast, contract}` -> `{text, sum, util}` ->
     `kernel` -> `element` -> `session::{profile, tree, scope, index, driver}` ->
     `session::{read, context, command, format}` -> `{wire, ffi}`.
   - Exception-free namespace prohibitions: forbids **every** `src/kernel/*.rs`
     and `src/element/*.rs` from importing `crate::session::*` (and forbids
     `src/element/<a_rule>.rs` from importing `src/element/<b_rule>.rs` and
     `src/kernel/*` from importing `crate::element::*`); restricts UTF-16/UTF-32
     arithmetic to `src/text.rs` alone.
   - Compile-time `assert!(size_of::<TapeRec>() == 16)` and
     `assert!(size_of::<ElemState>() == 16)`.
2. **Pre-Cutover Monoid Associativity & Forced Multi-Piece Seam Gate (`tests/piece_seams.rs`, active from Stage 3)**:
   - Property-tests associativity `combine(combine(A, B), C) == combine(A, combine(B, C))`
     and identity laws for every piece summary (`TickRunStats`,
     `RawUnescapedClose`, `AutolinkClose`, `[EscCloseStats; 2]`,
     `[RawDestStats; 2]`, `[UrlStats; 2]`, `EmailStats`,
     `(popped_bras, pushed_bras)` + `BraFlow` with idempotent `LinkBarrier`,
     `(popped_delims, pushed_delims)` + `DelimFlow` with idempotent `WordBreak`,
     `RowCells`, `PeerTail`, `CloserMask`) across split multi-byte delimiters
     (`--|>`, `-|->`, `?|>`, `]]|>`, `%|%`, `$|$`, `\|)`, `\` + `>`, `#` +
     `://`, `www.a.com/(x` + `)`, `user` + `@example.com`, `a` + `&#64;b.c`,
     and odd/even trailing backslashes).
   - Forces piece cuts at **every UTF-8 char boundary** (exhaustive 2-cut and
     3-cut sweeps on adversarial seam fixtures including `[![a [b](c)](d)](e)`,
     `[outer [[b](c)]{.cls}](e)`, `[x ^[a [b](c)]](e)`, `a&#64;b.c`,
     `a&#x40;b.c`, `a\@b.c`, `65,536`-asterisk `***...***x***...***` runs,
     `see ` || `https://a.com x` with BOF `[` insert/delete, `foo\nbar`,
     `> foo\n> bar`, `see https://a.com/*x* y`, `see https://a.com/_x_ y`,
     `www.a.com/*b* c`, `www.a.com/(x` || `)` with `)` edits, `3,000`-byte
     unbroken URLs, `^[https://a.com]`, `\_@b.c`, `user` || `@example.com`,
     `_a [*b_ c*`, `_a [*b_ c*]`, `_a [*b_ c*](/url)`, `*x [a*b* c]`,
     `*x [a*b* c](/url)`, `**x [*a**b* c*`, `xa**b** c` -> `**xa**b** c`,
     `Z [x` || `](u)` || `](v)` with BOF `[` insert/delete,
     `[a [b](c)] [d](e)`, `[outer [a [b](c)]](u)`, `#a#b`,
     `#https://example.com`, `#https:/` -> `#https://x`, `#a/`, `#1·2`,
     `*a [b* c]`, `*a [b* c](/url)`, ``[x](/a`b) *c* d` ``, ``[a `]` b](/url)``,
     `<https://example.com/a\>`, and BOF `*`/`[` insert/delete on
     `loose-end-paragraph`, `nested-cross-pairs`, `deferred-closers-single`, and
     `deferred-closers-nested`, plus seeded random `1..=32` B tiny-piece cuts
     across all `4,199` fixtures and `676` upstream examples), running
     `Kernel::step_line` + `Kernel::run_inline_host` over `SliceAhead` and
     asserting **100% AST, `Token`, and `MarkState` invariance** against unsplit
     single-piece execution and `oracle::baseline_parse` prior to Stage 4.
   - **Whole-Host Multi-Line `MarkState` Behavioral Correction (Stage 4 Cutover)**:
     Where the legacy `Session` per-line `Scan::Prose` tile tokenizer disagreed
     with whole-host inline parsing on multi-line prose constructs (e.g. a `<tag`
     or `("title` / `<dest` opener refuted after a line break such as `"<a\n]"`
     or `"[](<x\\>\n"`), the `Kernel` whole-host tape emits the true whole-host
     delimiter `MarkState` (`Text` when refuted across lines, `Unclosed` while
     genuinely open at host EOF, `Closed` when closed on a subsequent line).
     Pre-cutover `tests/block_skeleton.rs` pins exact `(Bounds, MarkRole, MarkState)`
     vectors for those 39 multi-line fixtures alongside prefix-by-prefix
     multi-line scripts, and Stage 4 promotes those scripts into
     `specs/editor/mark-states.json` once `Session` reads directly from `TapeWalker`.
3. **Three-Way Differential Oracle, `A2.1` Diff Completeness, & EOF-Closer Fuzz Gate (`tests/edits.rs`, `tests/diffs/mod.rs`, `fuzz/`)**:
   - At every edit step across all seeded fuzzers and dedicated
     `eof_edits_under_unclosed_openers` sequences (appending/deleting bytes
     completing `` ``` ``, `~~~`, `:::`, `$$`, `\]`, `---`, `...`, `%%`, and
     HTML closers `-->`, `?>`, `]]>`, `</script|pre|style|textarea>`), asserts
     `incremental_snapshot == fresh_session_open == markdown_core_oracle::baseline_parse`,
     plus `A2.1-Tile`, `A2.1-Container`, and `check_part` over `touched_parts`.
4. **Zero-Exemption Sublinear & Output-Sensitive Callgrind Gate (`scripts/correctness/check-rust-sublinear.mjs`)**:
   - `LISTED` and `PER_TILE` are deleted.
   - **Constant-output local shapes (`|Δpieces| = O(1)`)** must satisfy raw
     instruction ratio `<= 1.5×` at `10×` document size at `"start"`, `"middle"`,
     and `"end"` (and **max single-position ratio `<= 1.5×`** across all 16
     `SPREAD` positions!):
     - Existing 57 shapes (including `nested-list-tight-flip` and
       `table-align-flip` with zero instruction subtraction!), plus:
     - `repeated-bof-insert` and `repeated-midpoint-insert` (256-edit sequence);
     - `duplicate-def-winner-edit` (`N` duplicate `[dup]: /url_i` definitions,
       deleting/inserting/modifying the winner with `0` and `1` dependents);
     - `fenced-info-edit`, `callout-header-edit`, `trailing-anchor-attach`;
     - `wide-table-body-pipe` (`40,000` bounded-width cells, including full rows `row_cells == table_cols`);
     - `long-dest-line`, `long-attr-line`, `long-wide-backtick-code` (`> 64`
       backticks, interior and veiled edits);
     - `long-paragraph-with-email` (`10,000`-line plain-text paragraph with a
       midpoint email and `user` || `@example.com` seam edits at BOF, midpoint,
       and EOF) and `long-unbroken-word-no-at` (`50 KiB` unbroken `atext` word
       without `@`, edited at BOF, midpoint, and EOF);
     - `loose-end-paragraph` (`10,000`-line paragraph with static unmatched `[`
       and `*` lines, including BOF `*` and `[` insertions/deletions);
     - `nested-cross-pairs` (`**a\n` × `K` followed by `b**\n` × `K` and nested
       cross-line `[a\n` × `K` / `b]\n` × `K`, including BOF `*` and `[`
       insertions/deletions plus midpoint and EOF edits);
     - `deferred-closers-single` (`*a [` followed by `b* ` × `K`, both with and
       without trailing `]`, edited at BOF, midpoint, and EOF);
     - `deferred-closers-nested` (`*a ` × `K` + `[ ` + `b* ` × `K`, edited at
       BOF, midpoint, and EOF);
     - `eof-append-under-unclosed`.
   - **Genuinely cascading shapes (`|Δpieces| = Θ(K)` or `|Δparts_cell| = Θ(K)`)**—specifically
     `toggle-leading-backtick` (on `` `a` `b` `c` ... ``),
     `toggle-leading-emphasis`, `wide-cell-pipe-split` (inserting/deleting `|`
     inside a multi-piece cell splitting `*a ... b*` across `K` cell parts),
     `wide-table-col-count-change`, `setext-underline-toggle` (on a multi-tile
     paragraph), and `unclosed-bof-fence-toggle`—assert both:
     (a) `diff.tiles.len()` and `touched_parts` equal the exact oracle semantic
     tile/part diff (zero over-invalidation and zero missed `check_part` parts),
     and
     (b) **normalized instructions per changed piece/part** stays within
     `<= 1.5×` from `N` to `10N`!
5. **Rich-Command, Non-Monotonicity, and Extensibility Suite (`markdown-core-lsp/tests/commands.rs`, `tests/element_audit.rs`, `tests/extensibility.rs`)**:
   - Keystroke-by-keystroke typing of all 43 canonical constructs **plus
     non-monotonic sequences** (`**ABC*` -> `**ABC**`, `*(*foo*)*`, remote
     `[id]:` insertion/removal, fence open/close) verifying `RichPatch` tree
     equivalence against fresh `richFormattingRange` at every prefix and exact
     `CommandStability::{Provisional, BoundaryCommitted}` classification.
   - Round-trip grammar verification for all outbound `workspace/executeCommand`
     actions across UTF-8, UTF-16, and UTF-32.
   - `tests/element_audit.rs` verifying every built-in `ElementSpec` is synced
     with `features.json`, `specs/profiles/*.txt`, and `canonical-ast.json`;
     `tests/extensibility.rs` verifying single-struct embedder custom element
     registration end-to-end.
