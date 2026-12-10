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
lockstep audit updates, see
[`docs/plans/2026-12-10-callback-kernel-and-command-lsp-plan.md`](../plans/2026-12-10-callback-kernel-and-command-lsp-plan.md).

---

## 0. Architectural Axioms

Every design decision in this document is governed by six non-negotiable axioms:

1. **Core as Sole Scheduler and Sole Event Source**: The core kernel owns the
   input cursor, phase dispatch loop, checkpoint state, backtracking/memoization
   arena, and tape writer. Syntax elements never call other syntax elements,
   never hold or mutate a tokenizer, never allocate child tokenizers, and never
   splice event vectors.
2. **Callback-Only Core–Element Boundary**: Every Markdown construct (container,
   block leaf, definition, inline atom, delimiter family, bracket construct) is
   an isolated `ElementSpec` under `src/element/` communicating with the kernel
   exclusively through pure, typed callback hooks (`open`, `cont`, `settle`,
   `scan`, `pair`, `lower`, `slots`, `spell`, `command`). Adding a new syntax
   construct requires implementing one `src/element/<name>.rs` module and
   registering `&<name>::SPEC` in `element::ALL`—zero edits to kernel control
   flow, core cursor types, persistent tree summaries, or the LSP server.
3. **Zero Dual Mechanisms and Zero Stacked State Machines**: One semantic
   operation has one data model and one general algorithm. Legacy monolithic
   parsing (`parser::parse`, linear `Definitions`), multi-pass `EditMap` event
   splicing (`subtokenize`, `resolve::Name`), dual AST compilers
   (`to_ast::Compiler` alongside `to_ast::compile_tile_items`), physical
   multi-line tile bonding (`Hull` / `TileRecord::alone`), and triple retention
   (`block_events` + `sub_events` + `rel_items`) are removed rather than kept
   beside the new kernel.
4. **Strict Ownership Partition**: Each state layer has a single writer and
   strictly downward dependencies (`L0 Text -> L1 Kernel -> L2 Element -> L3
   Persistent Tree & Index -> L4 Readers & Command Planner -> L5 Wire/FFI Edge
   -> L6 Command-LSP Engine`). No layer duplicates syntax logic or caches
   through interior mutability.
5. **Unexempted Sublinear Local Edits (Start, Middle, End)**: Local edits at the
   beginning of file (BOF), middle, and end of file (EOF)—including repeated
   same-offset insertions, container header/attribute edits, list tight/loose
   flips, wide-table cell/pipe/alignment edits, long lines, and multi-line
   inline spans—execute in bounded `O(log B + piece)` work with **zero**
   instruction-subtraction exemptions in `check-rust-sublinear.mjs`.
6. **Parse Result Drives Full-Featured LSP and LSP as Source of Command**: A
   cross-platform zero-I/O `LspEngine` (reachable in-process via C ABI / Swift /
   Kotlin / WASM and over stdio JSON-RPC) projects both full LSP 3.17
   intelligence and **bidirectional rich-text formatting commands** directly
   from `(Snapshot, EditDiff)` without a second grammar, regex, or heuristic
   scanner.

---

## Part I — Complete Functional and Mechanism Gap Audit (`HEAD`)

Auditing `packages/markdown-core-rs`, `packages/markdown-core-lsp`, bindings,
and CI gates at `HEAD` (`91c05a3a`) reveals **18 concrete architectural,
algorithmic, and functional gaps** grouped into three categories.

### 1.1 Architecture, Ownership, and State-Machine Gaps (`G-ARCH`)

| ID | Defect | Exact Code Evidence (`packages/markdown-core-rs/src/`) | Architectural Violation |
| --- | --- | --- | --- |
| `G-ARCH-1` | **Parallel monolithic and incremental parse/compile pipelines** | 1. Monolithic path: `parser::parse` (`parser.rs:204–243`), `oracle::baseline_parse` (`oracle.rs:12–15`), `lib::events` (`lib.rs:43–72`), `Definitions { links: Vec<String>, notes: Vec<String> }` with linear `.iter().any(...)` scan (`parser.rs:188, 196`), `subtokenize::subtokenize` (`subtokenize.rs:80–156`), and `to_ast::Compiler` (`to_ast.rs:80–2780`).<br>2. Incremental path: `session::driver` (`driver.rs:1–9306`), `RelationIndex` (`session/index.rs`), `resolve_nested_links` (`driver.rs:8867–8913`, duplicating `subtokenize_cut`), `to_ast::compile_tile_items` (`to_ast.rs:2783–3928`), and `ScopeDriver` (`session/drive.rs:627–1987`).<br>3. Throwaway compile: `scan_tile_at` (`driver.rs:6572–6581`) runs `compile_block_record(..., &[], false)` solely to inspect `chain_break(&items)` and discards the resulting `Vec<TileItem>`. | Two parallel definition models, two subtokenization loops, and two AST lowering compilers coexist in production source. |
| `G-ARCH-2` | **Five stacked passes, four overlapping IRs, and triple retention per tile** | 1. Pass 1 (`scan_tile_once`, `driver.rs:6660–7376`) emits untyped `Vec<Event>` (~235 `event::Name` tags, `48+` bytes each) and runs 13 post-hoc `EditMap` splicers (`resolve::Name`, `resolve.rs:29–85`).<br>2. Pass 2 (`run_inline_host`, `driver.rs:8501–8739`) emits per-host `sub_events: Vec<Event>`.<br>3. Pass 3 (`compile_tile_events`, `driver.rs:9088–9108`) clones `block_events` and every host's `sub_events`, splices them via `EditMap::consume`, and compiles `Vec<TileItem>`.<br>4. Pass 4 (`unite`, `driver.rs:4411–4702`) re-runs `settle`, `recouple`, and `bond`/`part` (`TileRecord.alone`).<br>5. Pass 5 (`ScopeDriver` in `drive.rs:806–1987` + `Reader` in `read.rs:509–1779` + `tile_mark` in `tree.rs:2576–3216`) runs a second AST-assembly state machine (`Level`, `Frame`, `Run`, `Held`, `Def`, `Seam`) while re-walking `block_events` + `sub_events` to pair `Token`s and hash 43 `ast::Kind` arms.<br>6. `TileRecord` (`session/tree.rs:536–573`) permanently retains `block_events: Arc<Vec<Event>>`, `inline_slots[*].data.sub_events: Vec<Event>`, `rel_items: Arc<Vec<TileItem>>`, and `alone: Option<Arc<[Arc<TileRecord>]>>`. | Stacked state machines (`state::Name` + `resolve::Name` + `to_ast` + `unite` + `ScopeDriver` + `Reader`) redundantly re-encode and re-walk the same syntax facts four times. |
| `G-ARCH-3` | **Dead `DialectProfile` topological table; hardcoded mutual construct transitions** | 1. `RuleCtx` and `StepOutcome` specified in `docs/architecture/incremental-engine.md:75–106` **do not exist anywhere in code**.<br>2. `DialectProfile::ordered_per_phase` and `DialectProfile::rules_in` (`session/profile.rs:290, 352–355`) have **zero callers in `src/`** (called only in `tests/freeze.rs:51`). Reordering rules via `before`/`after` changes `ProfileId` without changing execution.<br>3. Dispatch is hardcoded in static arrays: `document::CONTAINERS` (`construct/document.rs:27–33`, where `BlockQuote` and `ListItem` ignore `RuleId`), `flow::CHOICE` (`construct/flow.rs:37–98`, where `BlankLine` and `Paragraph` bypass `RuleId`), `content::definition_before` (`construct/content.rs:92–103`, ignoring `RuleId::REFERENCE_DEF`), `text::CHOICE` (`construct/text.rs:47–136`), `string::CHOICE` (`construct/string.rs:26–39`), and index-to-`RuleId` switches in `choice.rs:123–177`.<br>4. Ad-hoc `tokenizer.has_feature(...)` checks are scattered across `attributes.rs`, `label_end.rs`, `attention.rs`, `block_identifier.rs`, `task_list_item_check.rs`, and `text.rs`. | Syntax constructs schedule each other directly via `State::Next(StateName::...)` / `State::Redo(...)`; the core is not the scheduler, and `DialectProfile` is an unused parallel table. |
| `G-ARCH-4` | **Leaky core ownership (`Tokenizer` embeds 65+ construct-specific fields)** | `Tokenizer<'a>` (`tokenizer.rs:1134–1330`) embeds `document: Document` (with boxed `child: Option<Box<Tokenizer>>` and directive `closer`), `ahead: Ahead`, `term: Option<usize>` (definition term), `resumed` / `cell` (table cell flags altering inline backtick `\|` escaping), `flow: FlowState` (`Table`, `TableRow`, `Raw(RawLeaf)`, `Line(LineLeaf)`), `brackets: Brackets` (Pandoc `CiteScan`, `Floor`, `Author`, `Far`, `Fate`), `lots: Vec<Lot>`, `lex: (LexMode, LexMode)`, `ends: SpanEnds` (64-bit bitmask hardcoding backticks, `$`, `%%`, HTML closers, quotes, `@key`), and `roles: BTreeMap<usize, BareRole>`. | Zero ownership firewall between core and grammar. Adding one syntax element requires editing 14+ central core files (`state.rs`, `resolve.rs`, `event.rs`, `choice.rs`, `tokenizer.rs`, `to_ast.rs` ×2, `tree.rs`, `scope.rs`, `drive.rs`, `read.rs`, `driver.rs`, `profile.rs`, `construct/{document,flow,text}.rs`). |

### 1.2 Local Edit Performance Gaps Across Front, Middle, and Tail (`G-PERF`)

| ID | Edit Scenario | Exact Code Evidence | Complexity Defect & Gate Status |
| --- | --- | --- | --- |
| `G-PERF-1` | **Repeated front (BOF) / same-gap insertions and duplicate-definition edits** | 1. `OrderKey(Vec<u64>)` (`session/index.rs:16–148`) starts at `1 << 24` in one unsigned `u64` limb; after ~24–64 repeated BOF or midpoint insertions, `OrderKey::between` (`index.rs:50–75, 106–113`) appends new `u64` limbs (`O(K)` key length after `K` local insertions).<br>2. `DefSlot` (`session/index.rs:250–254`) stores `candidates: Vec<((OrderKey, u32), Candidate)>` and `dependents: Vec<HostId>` as flat vectors, shifting and cloning `Θ(c)` entries whenever a label has `c = Θ(B)` duplicate definitions. | Degrades to **`O(K log B)`** under sustained BOF/same-gap typing and **`Θ(B)`** vector shifts/clones on duplicate-label edits. |
| `G-PERF-2` | **Container header, attribute, list-tightness, table-alignment, and `#id#` edits** | Editing fenced code info/attributes (` ```rust ` -> ` ```ts `), callout type/attributes (`> [!NOTE]` -> `> [!TIP]`), list tight/loose blank line, table delimiter alignment (`:-` -> `-:`), or trailing `#id#` triggers `Finder::reach` -> `Finder::sweep` (`session/driver.rs:1272–1447`) across **every enclosed tile** `first..=last` to emit `Cause::Container`. When `cast.is_empty()` (`driver.rs:1432–1437`, e.g. `#id#` attachment), `sweep` invokes `Reader::around` (`O(log B)`) per tile. | **`O(B_container)` to `O(B_container log B)`** in core and **`O(B_container)`** part re-reads in `markdown-core-lsp` (`language-server.md` `G8`). Masked in `check-rust-sublinear.mjs:18, 92–95` by subtracting `PER_TILE = 1200` instructions per listed tile (`LISTED`). |
| `G-PERF-3` | **Wide-table pipe (`\|`) edits in head, delimiter, or body rows** | 1. Head/delimiter `\|` edit changes `columns` inside `FlowState::Table { columns }` (`session/tree.rs:88`), invalidating `entry_state` on **all body rows** (`O(B_table)` full re-tokenization; untested in `CASES`).<br>2. Body row `\|` edit shifts `cells_before` baked into `own_mark` on every subsequent piece of the row (`Finder::spread`, `driver.rs:1146–1155`), widening `touched` to the row end. | **`O(B_table)`** on head/delimiter column-count edits; **`O(row_pieces)`** on body-row pipe edits (`wide-table-pipe` only tests 1,000 cells ≈ 10 tiles, hiding linear scaling inside `1.5×`). |
| `G-PERF-4` | **Multi-line inline spans (`Hull::bond`), loose-end paragraphs (`couple`), and long URLs/titles/attributes** | 1. `bond` (`driver.rs:4168–4278`) physically merges `K` line tiles into one monolithic `TileRecord` when `<...>`, `[a](url\n...)`, or `{#id\n.cls}` crosses lines; any edit inside runs `part` (`4303–4405`), doubling `ask` (`2711–2892`), and re-bonds all `K` lines (`O(bytes_in_hull)`).<br>2. `couple` (`brackets` at `driver.rs:5117–5197`) loops `paired` up to `hosts.len() + 1` passes across `tied` paragraph lines (`O(K^2)` worst case when `K` lines hold unmatched `[`).<br>3. `LexMode::veil` (`driver.rs:2553–2706`) only covers raw code/formula/comment/HTML `> 16 KiB`; a `40 KiB` link destination, title, or `{...}` attribute span has no veil and rescans `O(span_bytes)` via doubling `scratch: Vec<u8>`. | **`O(bytes_in_hull)`**, **`O(K^2)`** worst-case bracket coupling across multi-line paragraphs with loose ends, and **`O(span_bytes)`** on long non-raw inline constructs. |
| `G-PERF-5` | **Tail (EOF) appends with prior EOF-reaching lookahead** | Any earlier opener whose lookahead reached EOF (`TileSummary.far == old_total_bytes`, `driver.rs:7337`, `raw_lines.rs:286, 347`, e.g. unclosed `> %%` or fence) satisfies `far >= dirty_old_start` in `reopen` (`driver.rs:1794–1814`) on every EOF append, re-evaluating `closes_at` on each reopened opener tile even when the appended line cannot close it. | Unnecessary **`O(k log B)`** opener re-evaluations on every keystroke appended at EOF when `k` unclosed lookaheads exist earlier in the document. |
| `G-PERF-6` | **Double `Vec<u8>` rope copying and per-line boxed child `Tokenizer` allocations** | 1. `scan_tile_once` (`driver.rs:6666–6679`) copies `>= 2 KiB` (`window: Vec<u8>`) out of `TextStore`, doubling and restarting from tile byte 0 on `need_larger_window`.<br>2. `replace_tiles` (`driver.rs:2165`) copies `tile_buf: Vec<u8>` a second time for inline hosts and AST lowering.<br>3. `document::prepare_tile` (`document.rs:146`), `probe_line_prefix` (`driver.rs:6389`), `line_indent_after_containers` (`8150`), and `table::flow_start` allocate fresh parent + boxed `child` `Tokenizer`s and `Vec<Event>` buffers per probed line. | High constant-factor allocation churn on every edited piece, preventing zero-copy rope scanning. |
| `G-PERF-7` | **Read-time full subtree deep-cloning (`clone_shifted`)** | `ScopeDriver` (`session/drive.rs`) invokes `tree::clone_shifted` (`session/tree.rs:2265–2554`) across all 43 `ast::Kind` variants, deep-cloning every `Node`, `Vec<Node>`, `String`, and `Attributes` just to add `tile_start` to relative spans. | Unnecessary heap allocations on every `tile_nodes_in` and `materialize_ast` reader call. |
| `G-PERF-8` | **Benchmark & gate blind spots (`SPREAD` averaging and `bench_edits.rs` omissions)** | 1. `examples/sublinear.rs:180–191` sums instruction counts across 16 `SPREAD` positions on long lines, averaging out single-cut worst-case spikes.<br>2. `examples/bench_edits.rs:419` enforces the hard `p95 <= 20%` gate only on `[s1, s7..s12]`, omitting `s2..s6` (`s4` toggled fence). | Worst-case single-position spikes on long lines and container metadata edits can regress without failing CI. |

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
> interior mutability, strict downward module imports, UTF-16 isolated to
> `session::text`).

### 2.1 Seven-Layer Single-Writer Ownership Architecture

```mermaid
flowchart TD
    L0["L0 Text (session::text)<br/>TextStore, PositionMap, RopeCursor<br/>Owns UTF-8 chunks, line/row scans, UTF-8/16/32 maps"]
    L1["L1 Kernel (kernel::*)<br/>PhaseTable, ScanCursor, PairArena, TapeBuilder<br/>Sole scheduler & sole TapeRec emitter"]
    L2["L2 Elements (element::*)<br/>Stateless ElementSpec callback descriptors<br/>open / cont / settle / scan / pair / lower / slots / spell / command"]
    L3["L3 Persistent State (session::{tree, scope, index, driver})<br/>SumTree&lt;PieceRecord&gt;, RelationIndex (OwnerId-keyed), Snapshot, EditDiff"]
    L4["L4 Pure Readers & Planners (session::{read, drive, context, command, format})<br/>TilePart, RichTreeDelta, CursorContext, EditPlan, CanonicalFormatter"]
    L5["L5 Cross-Platform Edge (wire, ffi)<br/>MCB wire codec & C ABI / WASM exports"]
    L6["L6 Command-LSP Engine (markdown-core-lsp + Swift/Kotlin/ES bindings)<br/>Zero-I/O LspEngine (in-process & stdio JSON-RPC) + Rich-Format Command Stream"]

    L1 --> L0
    L1 --> L2
    L3 --> L0
    L3 --> L1
    L4 --> L3
    L5 --> L4
    L6 --> L4
    L6 --> L5
```

| Layer | Module Path | Sole Writer Of | May Read | Hard Prohibitions (Enforced by `tests/modules.rs` & `tests/surface.rs`) |
| --- | --- | --- | --- | --- |
| **L0 Text** | `markdown_core::session::text` | `TextStore` B-tree rope, `PositionMap`, `TextStats` (`LineScan`, `RowScan`, UTF-8/16/32 counts) | Nothing above L0 | Zero syntax awareness; sole place in repository performing UTF-16/UTF-32 code-unit arithmetic. |
| **L1 Kernel** | `markdown_core::kernel` | `ScanCursor`, `PairArena`, `BarrenCache`, `Tape` (`Arc<[TapeRec]>`) | L0 (`RopeCursor`), L2 (`ElementSpec` function pointers via `PhaseTable`) | Zero construct-specific fields! Never imports concrete `element::<name>` modules; dispatches strictly through `DialectProfile`'s compiled `PhaseTable`. |
| **L2 Elements** | `markdown_core::element::*` | Nothing persistent (returns `Copy` `ElemState` payloads and declarative `Outcome` values to L1) | Read-only `RopeCursor` & scoped kernel probe contexts passed as callback arguments | Cannot call other elements, cannot mutate `Tape` directly except via kernel-handed `Claim` / `Candidate` outcomes, cannot allocate tokenizers or `Vec<Event>`. |
| **L3 State** | `markdown_core::session::{tree, scope, index, driver}` | `PieceRecord`, `TileTree` (`SumTree`), `RelationIndex`, `DriverState`, `Snapshot`, `EditDiff` | L0, L1, `DialectProfile` | Never calls L4 readers; stores **only** compact relative `Arc<[TapeRec]>` per piece (no `Vec<Event>`, no `TileItem`, no `alone` hulls, no `OrderKey(Vec<u64>)`). |
| **L4 Readers & Planners** | `markdown_core::session::{read, drive, context, command, format}` | Nothing persistent (pure projections over `&Snapshot` and `(&Snapshot, &Snapshot, &EditDiff)`) | L0, L2 (`lower`/`slots`/`spell`/`command` hooks), L3 | Zero mutation, zero parse-counter increments, zero interior mutability. |
| **L5 Edge** | `markdown_core::{wire, ffi}` | Outbound `MCB` buffers and opaque FFI handles | L0 (`SourceText` unit conversion), L3 (`Session`), L4 | Zero syntax or offset math outside `SourceText`. |
| **L6 Command-LSP** | `markdown_core_lsp` (+ C/Swift/Kotlin/ES LSP packages) | Per-document `Session` + incremental per-tile projection cache (`DocState`), LSP protocol responses & notifications | Public `markdown_core::{ast, session}` interface only | Zero regexes, zero manual multi-part share stitchers, zero `pub(crate)` or `#[doc(hidden)]` access, zero file/network I/O inside `LspEngine`. |

---

### 2.2 Core–Element Callback Protocol and Single-Tape IR (Code-Level Blueprint)

#### 2.2.1 Single Compact Relative `Tape` (`src/kernel/tape.rs`)

Instead of `Vec<Event>` (48+ bytes/event) + `EditMap` splices + `Vec<TileItem>` +
`ScopeDriver` + `Reader` re-walks, every bounded piece (`512..=1536` UTF-8 bytes)
produces **one immutable relative tape** `Arc<[TapeRec]>` (`16` bytes per
record, 100% `Copy`, tile-relative `u32` byte offsets):

```rust
// packages/markdown-core-rs/src/kernel/tape.rs

use crate::session::profile::RuleId;
use crate::session::{MarkRole, MarkState};

/// Compact 16-byte opaque state carried for an open container or block construct.
/// Interpreted exclusively by the owning `ElementSpec` callbacks (identified by `rule`).
#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
pub struct ElemState {
    pub rule: RuleId,
    pub flag: u16,
    pub word_a: u32,
    pub word_b: u32,
}

/// Exact classification of every record in a piece's single relative `Tape`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RecSort {
    /// Opens a structured AST construct owned by `rule`; `mate` indexes its `Exit`
    /// in this piece, or `u32::MAX` when the construct continues into the next piece.
    Enter {
        rule: RuleId,
        flag: u16,
        mate: u32,
    },
    /// Closes the construct opened at `mate` (or `u32::MAX` when opened in an earlier piece).
    Exit {
        rule: RuleId,
        flag: u16,
        mate: u32,
    },
    /// Lossless leaf byte partition: every byte in `[0, piece_len)` is covered by
    /// contiguous `Leaf` records in strictly increasing offset order.
    Leaf(LeafSort),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LeafSort {
    /// Presented content bytes of the innermost open construct (`escaped` tells whether escapes occur).
    Content { escaped: bool },
    /// Syntax delimiter (`*`, `**`, `[`, `](`, `` ` ``, `#`, ```` ``` ````, `:::`, `$$`, `{`, `}`).
    Delimiter {
        role: MarkRole,
        state: MarkState,
        /// `u32::MAX` when unpaired or paired across pieces (resolved via `TileStats` balance).
        local_mate: u32,
    },
    /// Enclosing container continuation prefix (`>`, list marker/indent, `: `, footnote indent).
    Prefix { depth: u16 },
    /// Inter-token / inter-block whitespace or line break (`\n`, `\r\n`, `\r`).
    Space { line_break: bool },
    /// Marker-shaped bytes refused by grammar rules (`Miss::Refused` or failed flanking).
    Literal,
}

/// 16-byte relative record: the sole stored syntax representation inside `PieceRecord`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct TapeRec {
    /// Piece-relative half-open UTF-8 byte interval `[rel_start, rel_end)`.
    pub rel_start: u32,
    pub rel_end: u32,
    /// Auxiliary payload index into `TapeAux` (for decoded attributes, destinations, or definitions).
    pub aux: u32,
    pub sort: RecSort,
}
```

**Why `TapeRec` eliminates all 5 stacked passes**:
- **Lossless tokens (`R1` & `R3`)**: Iterating `RecSort::Leaf` records in a
  piece directly yields `Token`s (`Content`, `Delimiter(Mark)`, `Prefix`,
  `Space`, `Literal`) with exact `MarkState` and `local_mate` in one linear scan
  with **zero** event re-walk.
- **Per-part AST & whole AST (`R2`)**: `RecSort::Enter` / `RecSort::Exit` invoke
  the owning `ElementSpec`'s `lower` callback directly to build `TileNodes` or
  `ast::Node`, with **zero** `to_ast::Compiler` vs `compile_tile_items`
  duplication.
- **Memory**: `16` bytes per `TapeRec` vs `48+` bytes per `Event` × 2 copies +
  `TileItem` (~75% memory reduction per `PieceRecord`).

#### 2.2.2 Zero-Copy `RopeCursor` and Kernel Probe Contexts (`src/kernel/cursor.rs`)

```rust
// packages/markdown-core-rs/src/kernel/cursor.rs

use crate::ast::Bounds;
use crate::session::index::DefLookup;
use crate::session::profile::{DialectProfile, Feature, RuleId};
use crate::session::text::TextStore;
use crate::util::line::{Line, LineScan};
use crate::util::row::RowScan;

/// Zero-copy cursor reading directly across `TextStore` leaf slices (`512..=1024` B).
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

    /// Associative `O(log N)` line-level summary query without scanning intermediate bytes.
    pub fn line_end(&self, from: usize) -> usize { self.store.line_end_from(from) }
    pub fn line_scan(&self, bounds: Bounds) -> LineScan { self.store.scan(bounds) }
    pub fn row_scan(&self, bounds: Bounds) -> RowScan { self.store.row(bounds) }
    pub fn next_line_with(&self, from: usize, mask: Line) -> Option<usize> {
        self.store.line_from(from, mask)
    }
}

/// Uniform failure classification for `MarkState` (`Unclosed` vs `Literal`) and `BarrenCache`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Miss {
    /// Input reached piece/host/document boundary while construct remained completable.
    Exhausted { read_to: usize },
    /// Byte at `at` made completion syntactically impossible regardless of suffix bytes.
    Refused { at: usize },
}
```

#### 2.2.3 Unified `ElementSpec` Callback Contract (`src/element/spec.rs`)

Every syntax construct implements `ElementSpec`. The kernel compiles all active
`ElementSpec`s in a `DialectProfile` into `PhaseTable` (mapping `(Phase, u8) ->
&[&'static ElementSpec]` in topological `before`/`after` DAG order) and executes
those callbacks directly:

```rust
// packages/markdown-core-rs/src/element/spec.rs

use crate::ast::{Attributes, Bounds, Kind, Node};
use crate::kernel::cursor::{Miss, RopeCursor};
use crate::kernel::tape::{ElemState, LeafSort, TapeRec};
use crate::session::index::{DefKey, DefRecord};
use crate::session::profile::{DialectProfile, Feature, Phase, RuleId};
use crate::session::MarkRole;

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

/// Declarative block continuation model owned by the kernel across lines/pieces.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FlowKind {
    /// Complete single-line block leaf (ATX heading, thematic break, standalone `#id#`).
    OneLine,
    /// Indented or prefixed container frame (`>`, list item, `: `, footnote, `:::`).
    Container { indent_cols: u16 },
    /// Multi-line raw literal leaf (fenced code, formula block, HTML block, comment, frontmatter).
    RawLeaf { closer_hint: Option<crate::util::line::Line> },
    /// Interruptible prose lines (paragraph, pending setext heading content, reference definitions).
    Prose,
    /// Structured row/cell flow (pipe table header, delimiter rule, body rows).
    TableRows,
}

/// Read-only + scoped emission probe handed by `Kernel` to `BlockHooks`.
pub struct BlockProbe<'a, 'b> {
    pub profile: &'a DialectProfile,
    pub cursor: RopeCursor<'a>,
    pub line_bounds: Bounds,
    pub indent_cols: usize,
    pub at_doc_start: bool,
    pub prose_open: bool,
    pub containers: &'b [ElemState],
    sink: &'b mut ClaimSink,
}

impl BlockProbe<'_, '_> {
    /// Record a lossless leaf token (`Prefix`, `Delimiter`, `Content`, `Space`, `Literal`)
    /// inside the candidate block prefix or line. Rolled back automatically by `Kernel` on `Miss`.
    pub fn emit_leaf(&mut self, bounds: Bounds, sort: LeafSort) {
        self.sink.push_leaf(bounds, sort);
    }

    /// Declare an inline host slice inside this block line to be scheduled in `Inline` phases.
    pub fn emit_host(&mut self, bounds: Bounds, slot: u16, in_cell: bool) {
        self.sink.push_host(bounds, slot, in_cell);
    }

    /// Contribute a link reference or footnote definition to `RelationIndex`.
    pub fn emit_def(&mut self, def: DefRecord) {
        self.sink.push_def(def);
    }
}

pub enum ProbeOutcome {
    Claim {
        next_pos: usize,
        read_to: usize,
        state: ElemState,
        flow: FlowKind,
    },
    Miss(Miss),
}

pub enum ContOutcome {
    /// Container or raw leaf continues on this line after advancing to `next_pos`.
    Continue { next_pos: usize, state: ElemState },
    /// Closing fence/marker matched on this line; construct exits cleanly at `next_pos`.
    Close { next_pos: usize, state: ElemState },
    /// Construct does not continue on this line; kernel closes it before `line_bounds.start`.
    End { read_to: usize },
}

pub enum SettleOutcome {
    /// Keep preceding block as-is.
    Keep,
    /// Recast preceding open `Prose` block into `new_rule` (e.g., `HeadingSetext` recasting `Paragraph`).
    RecastProse { new_state: ElemState, consumed_to: usize },
    /// Attach metadata (`#id#` anchor or block `{attrs}`) onto preceding anchorable peer/container.
    AttachMeta { consumed_to: usize, anchor: Option<Bounds>, attrs: Option<Bounds> },
}

pub struct BlockHooks {
    pub open: fn(&mut BlockProbe<'_, '_>) -> ProbeOutcome,
    pub cont: Option<fn(&mut BlockProbe<'_, '_>, ElemState) -> ContOutcome>,
    pub settle: Option<fn(&mut BlockProbe<'_, '_>, ElemState) -> SettleOutcome>,
}

/// Inline probe handed by `Kernel` to `InlineHooks::scan`.
pub struct InlineProbe<'a, 'b> {
    pub profile: &'a DialectProfile,
    pub cursor: RopeCursor<'a>,
    pub host_bounds: Bounds,
    pub in_table_cell: bool,
    pub prev_scalar: Option<char>,
    sink: &'b mut InlineSink,
}

pub enum InlineOutcome {
    /// Complete self-contained inline construct (`\x`, `&amp;`, `` `code` ``, `$x$`, `<url>`, `[[x]]`, `#topic`).
    Atom {
        next_pos: usize,
        read_to: usize,
        state: ElemState,
    },
    /// Candidate delimiter run or bracket token pushed onto the kernel's generic `PairArena`.
    Candidate {
        next_pos: usize,
        token: PairToken,
    },
    /// Construct did not match at cursor; kernel records `Miss` in `BarrenCache` and `MarkState`.
    Miss(Miss),
}

/// Generic delimiter/bracket candidate managed by `Kernel::PairArena` across intra-line and multi-line pieces.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PairToken {
    pub rule: RuleId,
    pub group: u8,
    pub can_open: bool,
    pub can_close: bool,
    pub run_len: u16,
    pub flag: u16,
}

pub enum PairVerdict {
    /// Open and close candidates pair into `rule`, consuming `open_take` and `close_take` bytes
    /// from the respective delimiter runs and advancing suffix cursor to `suffix_end` (for `[a](b)` / `[a]{.c}`).
    Paired {
        state: ElemState,
        open_take: u16,
        close_take: u16,
        suffix_end: Option<usize>,
    },
    /// Balanced brackets that lack an active definition in `RelationIndex` -> `MarkState::Unresolved`.
    Unresolved {
        probed_def: DefKey,
        label_bounds: Bounds,
    },
    /// Candidates cannot pair with each other (e.g., rule-of-three mismatch); keep searching stack.
    Pass,
}

pub struct InlineHooks {
    pub scan: fn(&mut InlineProbe<'_, '_>) -> InlineOutcome,
    pub pair: Option<fn(&PairCheck<'_>, PairToken, PairToken) -> PairVerdict>,
}

/// Semantic projection, completion slot, syntax spelling, and rich-command hooks.
pub struct SemanticHooks {
    /// Project `TapeRec::Enter..Exit` directly into canonical `ast::Kind` without intermediate IRs.
    pub lower: fn(&LowerView<'_>, ElemState, Vec<Node>) -> Kind,
    /// Completion slots exposed when cursor lies inside an open or finished instance of this element.
    pub slots: &'static [SlotSpec],
    /// Grammar-verified value serializer for a `SlotKind` owned by this element.
    pub spell: Option<fn(&SpellView<'_>, SlotKind, &str, bool) -> Option<SpelledText>>,
    /// Bidirectional rich-text formatting command hook:
    /// - `read_rich`: turns a formed `TapeRec` span into a `RichDirective` (e.g. `*ABC*` -> `Emphasis("ABC")`)
    /// - `plan_edit`: turns an outbound editor action (toggle/wrap/unwrap/enter) into source `TextEdit`s.
    pub command: Option<CommandHooks>,
}

/// Complete, self-contained registration descriptor for one Markdown construct.
pub struct ElementSpec {
    pub id: RuleId,
    pub name: &'static str,
    pub phase: Phase,
    pub feature: Option<Feature>,
    pub starts: ByteMask,
    pub before: &'static [RuleId],
    pub after: &'static [RuleId],
    pub requires: &'static [RuleId],
    pub can_interrupt_paragraph: bool,
    pub block: Option<BlockHooks>,
    pub inline: Option<InlineHooks>,
    pub semantic: SemanticHooks,
}
```

#### 2.2.4 How Adding a New Syntax Construct Looks (`src/element/<name>.rs`)

Under this contract, adding a syntax construct—for example `src/element/topic.rs`
(`#topic/subtopic`) or `src/element/marks.rs` (`==highlight==`) or a future
callout/directive extension—touches **one file** plus one line in `element::ALL`:

```rust
// packages/markdown-core-rs/src/element/topic.rs

use crate::ast::{Kind, Node};
use crate::element::spec::{
    ByteMask, CommandHooks, ElementSpec, InlineHooks, InlineOutcome, InlineProbe,
    LowerView, SemanticHooks, SlotKind, SlotSpec, SpellView, SpelledText,
};
use crate::kernel::cursor::Miss;
use crate::kernel::tape::{ElemState, LeafSort};
use crate::session::profile::{Feature, Phase, RuleId};
use crate::session::{MarkRole, MarkState};

fn scan_topic(probe: &mut InlineProbe<'_, '_>) -> InlineOutcome {
    let start = probe.cursor.pos();
    if !valid_topic_border(probe.prev_scalar) {
        return InlineOutcome::Miss(Miss::Refused { at: start });
    }
    let mut cur = probe.cursor;
    cur.step(1); // '#'
    let name_start = cur.pos();
    let mut has_non_numeral = false;
    while let Some(b) = cur.peek() {
        if is_topic_byte(b) {
            if !b.is_ascii_digit() {
                has_non_numeral = true;
            }
            cur.step(1);
        } else {
            break;
        }
    }
    if cur.pos() == name_start || !has_non_numeral {
        let miss = if cur.at_end() && cur.pos() == name_start {
            Miss::Exhausted { read_to: cur.pos() }
        } else {
            Miss::Refused { at: cur.pos() }
        };
        return InlineOutcome::Miss(miss);
    }
    let end = cur.pos();
    probe.emit_delimiter(start..name_start, MarkRole::Open, MarkState::Paired);
    probe.emit_content(name_start..end, false);
    InlineOutcome::Atom {
        next_pos: end,
        read_to: end,
        state: ElemState {
            rule: RuleId::TOPIC_INLINE,
            flag: 0,
            word_a: 1, // delimiter byte len ('#')
            word_b: 0,
        },
    }
}

fn lower_topic(view: &LowerView<'_>, _state: ElemState, _children: Vec<Node>) -> Kind {
    Kind::Topic {
        name: view.content_str().to_string(),
    }
}

fn spell_topic(_view: &SpellView<'_>, _slot: SlotKind, value: &str, _closed: bool) -> Option<SpelledText> {
    if value.is_empty() || value.bytes().all(|b| b.is_ascii_digit()) || !value.bytes().all(is_topic_byte) {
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
    can_interrupt_paragraph: false,
    block: None,
    inline: Some(InlineHooks {
        scan: scan_topic,
        pair: None,
    }),
    semantic: SemanticHooks {
        lower: lower_topic,
        slots: &[SlotSpec::one(SlotKind::TopicName, b"#")],
        spell: Some(spell_topic),
        command: Some(CommandHooks::PREFIX_ATOM),
    },
};
```

Look at what `topic.rs` did **not** touch:
- No variant added to `state::Name`, `resolve::Name`, or a 235-variant `event::Name`.
- No branch added to `Tokenizer`, `to_ast::Compiler`, `to_ast::compile_tile_items`,
  `ScopeDriver`, `Reader`, or `markdown-core-lsp` (`SlotSpec`, `spell_topic`,
  and `CommandHooks` automatically register completion, spelling, semantic
  tokens, and rich-command projection!).

---

### 2.3 Sublinear `O(log B)` Local Edits Across Front, Middle, and Tail

Every single bottleneck identified in `G-PERF-1..8` is solved by fixing the
underlying data model rather than adding special-case branches:

#### 2.3.1 Two-Level De-Amortized `OrderStamp` and Persistent `CandidateTree` (`G-PERF-1`)

- **Root cause**: `OrderKey(Vec<u64>)` grew to `O(K)` limbs under repeated BOF or
  same-gap insertions, while `DefSlot.candidates: Vec<...>` (`session/index.rs:252`)
  shifted `Θ(c)` items linearly when `c = Θ(B)` duplicate definitions shared one
  normalized label (and scanning all `c` candidates via `TileTree` lookups would
  cost `Θ(B log B)` on duplicate-winner deletion).
- **Model fix (one general algorithm, zero cardinality branches, strict worst-case `O(log B)`)**:
  - Partition `TileTree` leaves into contiguous buckets (`BucketId(u32)`, size
    `16..=64` pieces) backed by a persistent radix-64 vector
    `BucketTags: PersistentRadixVec<u128>` (`O(1)` lookup in `<= 3` array loads,
    `Send + Sync`, zero interior mutability):
    - Each piece carries a fixed-size `OrderStamp { bucket: BucketId, local_tag: u64 }`
      (`12` bytes, `Copy`, zero heap limbs). Within a bucket of `<= 64` pieces,
      `local_tag` steps by `1 << 56`. When a bucket exceeds `64` pieces after
      repeated insertions at BOF or any midpoint `(A, B)`, it splits into two
      `32`-piece buckets (`<= 64` local entries refreshed in `O(log B)`), and
      one new `BucketId` enters `BucketTags`.
    - `BucketTags` maintains `u128` upper tags via Willard/Bender de-amortized
      weight-balanced tag maintenance, advancing at most `O(log B)` `u128`
      slots in `BucketTags` per bucket split without touching untouched
      `CandidateTree` nodes (since candidates store `BucketId`, not raw `u128`
      tags).
    - Comparing any two `OrderStamp`s `(b1, l1)` and `(b2, l2)` is **strict
      `O(1)`**: `l1.cmp(&l2)` when `b1 == b2`, else
      `bucket_tags.get(b1).cmp(&bucket_tags.get(b2))`.
  - In `RelationIndex`, every `DefSlot` stores `candidates` as an order-aware
    persistent balanced B-tree `CandidateTree` ordered by `(OrderStamp, local_ord: u16)`
    (using `BucketTags` for `O(1)` node comparisons) with its leftmost leaf
    cached as `winner` at the subtree root, and stores `dependents` as a
    persistent balanced B-tree over `OwnerId`:
    - Inserting or removing any candidate—including deleting or replacing the
      winning definition among `c = Θ(B)` duplicate `[dup]:` definitions—runs
      one uniform persistent B-tree update in **strict worst-case `O(log c) <= O(log B)`**
      with **zero** single-candidate special-case branches.
    - Reading the winning definition is **`O(1)`** from the `CandidateTree` root
      summary for every cardinality `c >= 1`.

#### 2.3.2 Separate `ContainerDelta` from `TileDelta` (`G-PERF-2` & `G8` Closed, `LISTED` Deleted)

- **Root cause**: Editing an enclosing container's header or summary (` ```rust `
  -> ` ```ts `, `> [!NOTE]` -> `> [!TIP]`, list `tight` flip, table column
  alignment `:-` -> `-:`, or trailing `#id#` attachment) swept all `B_container`
  interior tiles to emit `B_container` copies of `TileDelta { causes: Container }`
  even though zero interior `PieceRecord`s changed.
- **Model fix**: Split `EditDiff` cleanly into piece-level deltas (`tiles`) and
  container-shell deltas (`containers`):

```rust
// packages/markdown-core-rs/src/session/mod.rs

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct EditDiff {
    pub base_revision: Revision,
    pub new_revision: Revision,
    pub text_edits: Vec<CommittedEdit>,
    /// Tiles whose own bytes, tokens, inline structure, or resolved reference target changed.
    pub tiles: Vec<TileDelta>,
    /// Enclosing containers whose inherited `NodeHead` shell fields changed without
    /// altering interior tile bytes or tokens (`O(changed_containers)`, never `O(B_container)`).
    pub containers: Vec<ContainerDelta>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ContainerDelta {
    /// Opening tile `OwnerId` identifying the container instance.
    pub opener_owner: OwnerId,
    /// Full container byte span `[start, end)` in `new_revision`.
    pub bounds: Bounds,
    /// Nesting depth (`0`-based outermost) of the changed `NodeHead`.
    pub depth: u16,
    /// Bitmask of altered shell fields (`INFO | ATTRIBUTES | ANCHOR | TIGHT | COLUMNS | CLOSED | VARIANT`).
    pub altered_fields: ShellFields,
}
```

- **Why this is exact and strictly `O(log B)`**:
  - `Snapshot::tile_read_in(tile, bounds)` already computes `path: Vec<NodeHead>`
    on demand in `O(log B)` from `TileTree` summaries (`ScopeStats`). Any reader
    querying an interior tile immediately receives the updated `NodeHead`.
  - Consumers like `markdown-core-lsp`'s `Ledger` store **piece-own facts** in
    `Parts` (which do not depend on `CodeBlock.info` or `List.tight`!) and update
    container-level facts in **`O(1)`** from `EditDiff::containers`. Consumers
    that render container styles over visible lines intersect `ContainerDelta.bounds`
    with the active viewport in `O(1)`.
  - `Finder::sweep` (`O(B_container)`), `PER_TILE = 1200` in
    `scripts/correctness/check-rust-sublinear.mjs`, and the `G8` exception in
    `packages/markdown-core-lsp/tests/locality.rs` are **all deleted**.

#### 2.3.3 Sublinear Wide-Table Column & Pipe Edits (`G-PERF-3`)

1. **Column-count-free body checkpoint**: Replace `FlowState::Table { columns }`
   on body rows with `FlowState::TableBody` (boolean table membership). Whether
   a table forms still requires `head_cells == rule_cells` across the header and
   delimiter rows (checked in `O(log N)` via `TextStore::row_scan`). Once
   `is_table` holds before and after an edit in the header/delimiter row (e.g.,
   adding/removing a column in both rows or flipping `:-` -> `-:`), **zero**
   body rows are re-tokenized; column alignments and column count are read on
   demand from the delimiter row's `PieceStats` monoid in `O(log B)`, and one
   `ContainerDelta` (`ShellFields::COLUMNS`) is emitted in `O(1)`.
2. **Piece-relative cell monoid**: Remove `cells_before` from `PieceRecord`'s
   stored fingerprint (`own_mark`). Instead, `PieceStats` sums `closed_cells: u32`
   across pieces of a `TableRow`. Inserting or deleting `|` inside piece `p` of
   a 40,000-cell row re-tokenizes **only piece `p`** (and at most its immediate
   seam neighbor); the starting column `NodeHead.offset` of every subsequent
   piece `q > p` shifts implicitly in `TileTree` in `O(log P)` without touching
   suffix pieces!

#### 2.3.4 Parameterized Multi-Piece Span Summaries, Two-View Veiling, & `O(d + log K)` Tree Pairing (`G-PERF-4`)

1. **Delete physical `Hull::bond` and `TileRecord::alone`**: Every piece in
   `TileTree` remains `512..=2048` bytes regardless of whether an inline
   construct spans 2 lines or 50,000 bytes.
2. **Parameterized closer-location monoids + two-view interior veiling (zero delimiter-length truncation)**:
   Because CommonMark §6.1 backtick code spans accept an **unrestricted** run
   length `n: usize` (`raw_text::sequence_open`) and raw link destinations count
   balanced unescaped parentheses up to `LINK_DESTINATION_BALANCE_MAX = 32`
   (`parts/destination.rs`), multi-piece inline continuations cannot be flattened
   into a naive fixed `[LexExit; K]` state array without truncating valid syntax.
   Instead, `TileStats` combines three `O(1)`-composable associative summaries
   with the two-view `(normal_view, veiled_view)` projection:
   - **Unrestricted backtick runs (`Code { len: usize }`)**:
     - Boundary run fusion `(lead_ticks: u32, tail_ticks: u32, all_ticks: bool)`
       composes maximal backtick runs that straddle piece cuts in `O(1)`.
     - Exact bitmap `ticks_1_to_64: u64` in `TileStats` (`O(1)` bitwise OR)
       locates the first maximal backtick run of exact length `n <= 64` via
       `TileTree::run_ahead` in `O(log B)`.
     - Sparse order-indexed `LargeTickIndex` (`PersistentBTree<usize, OrderSet>`
       using §2.3.1's `OrderStamp` for maximal runs with `n > 64`, of which at
       most `N / 65` can exist in `N` bytes) locates the first exact-length
       `n > 64` closing run via `O(log B)` successor search—preserving exact
       CommonMark behavior for arbitrary `usize` backtick lengths while keeping
       `TileStats::combine` strictly `O(1)`.
   - **Parenthesis-balanced destinations & fixed-closer spans (`LinkDest`,
     `LinkTitle`, `AttrBlock`, `AutolinkAngle`, `Formula`, `Comment`, `Html`)**:
     - `RawDestScan` summarizes `(first_stop_rel: Option<u32>, paren_balance: Balance, max_open_excess: u32)`
       over unescaped `(`, `)`, space, and ASCII control in `O(1)` (`Balance::combine`,
       enforcing `LINK_DESTINATION_BALANCE_MAX = 32`).
     - `StopByteMask: u32` summarizes unescaped closing and rejecting markers
       (`>`, `"`, `'`, `)`, `}`, `\n`, `$`, `$$`, `\)`, `%%`, `-->`, `?>`, `]]>`)
       to locate the closing or rejecting piece via `TileTree::run_ahead` in
       `O(log B)`.
   - **Two-view interior projection**: Once the opening piece `p` and closing
     piece `q` of any multi-piece inline span are paired in `O(log B)`, every
     strictly interior piece `(p + 1 .. q - 1)` is never re-tokenized when the
     opener or closer edits; root-to-leaf readers select its pre-summarized
     `veiled_view` (raw literal content, or string-escape-aware content for
     destinations/titles) in `O(1)` per skipped subtree.
3. **Tree-guided `O(d + log K)` delimiter/bracket pairing**: Replace the
   `O(K^2)` `brackets` loop over all `hosts` in a `K`-line paragraph with a
   monoid stack reduction (`BracketBalance` + `DelimiterSummary` in `TileStats`)
   that skips balanced subtrees in `O(log K)` and re-evaluates only pieces whose
   inbound/outbound `PairVerdict` delta actually changed.

#### 2.3.5 Bitmask-Guarded `UnclosedEof` Wakeups & Zero-Copy Scanning (`G-PERF-5..7`)

- **EOF append optimization (`G-PERF-5`)**: Split `TileStats.max_reach` into
  `bounded_reach: usize` and `eof_closer_mask: LineMask` (a `u16` bitmask of
  line shapes that could close an open unclosed construct: `FENCE_BACKTICK`,
  `FENCE_TILDE`, `FENCE_COLON`, `FENCE_DOLLAR`, `COMMENT_PERCENT`, `FRONT_RULE`,
  `HTML_END`). On an edit whose new text has `LineScan` summary `edit_mask`,
  earlier unclosed-to-EOF tiles are woken **only** if `(eof_closer_mask &
  edit_mask) != 0`. Appending prose at EOF wakes **zero** earlier tiles (`O(1)`).
- **Zero-copy scanning & arena-borrowed views (`G-PERF-6..7`)**: `RopeCursor`
  reads directly from `Arc<TextLeaf>` chunks with zero `window: Vec<u8>` or
  `tile_buf: Vec<u8>` copies; container continuation probes run `BlockHooks::cont`
  directly on `RopeCursor` with zero scratch `Tokenizer` allocations; `TapeRec`
  projects `TilePart` in a single pass without `clone_shifted` deep-cloning
  untouched subtrees.

---

### 2.4 Full-Featured LSP and "LSP as Source of Command" Blueprint

#### 2.4.1 Core Reader Consolidation (`Snapshot` Additions Closing `G3–G8` and `G-LSP-6`)

Before L6 (`markdown-core-lsp`) touches any result, L4 (`markdown_core::session`)
exposes one unified, single-walk piece reader and complete semantic resolvers so
LSP holds **zero** syntax heuristics or multi-part stitchers:

```rust
// packages/markdown-core-rs/src/session/mod.rs (public L4 reader additions)

impl Snapshot {
    /// Single-walk reader returning AST heads/nodes, lossless tokens, exact cross-piece
    /// `WholeSpan` bounds for every construct meeting `bounds`, and syntax flags in one pass.
    pub fn tile_read_in(&self, tile: usize, bounds: Bounds) -> Option<TilePart>;

    /// Universal intra-document declaration & usage lookup covering link references,
    /// footnotes (`G3`), heading anchors (`#slug` & `{#id}`), `#block-id#`, and `@specimen`.
    pub fn resolve_dest(&self, key: &DestKey) -> Option<ResolvedDest>;

    /// Exact cursor syntactic context (`O(log B + piece)` directly from `TapeRec` open frames
    /// and `MarkState::Unclosed` delimiters—no `O(p)` prefix reparse!).
    pub fn context_at(&self, byte: usize) -> CursorContext;

    /// Grammar-verified value serializer for completion & rename in `slot`.
    pub fn spell_slot(&self, slot: &ActiveSlot, value: &str) -> Option<SpelledEdit>;

    /// Read rich-text formatting spans and newly triggered syntax-to-format commands
    /// across `diff` (`O(changed_pieces + log B)`).
    pub fn read_rich_delta(&self, prior: &Snapshot, diff: &EditDiff) -> RichDelta;

    /// Plan grammar-verified source `Edit`s for an outbound rich-editor formatting/structural action.
    pub fn plan_command(&self, req: &RichCommandReq) -> Result<EditPlan, CommandFault>;

    /// Canonical AST-preserving Markdown serializer for document or range formatting.
    pub fn format_markdown(&self, range: Option<Bounds>) -> String;
}

/// Exact whole-construct decomposition emitted by `tile_read_in` and `read_rich_delta`
/// (eliminating all 4 manual share stitchers in `markdown-core-lsp`).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct WholeConstruct {
    pub owner: OwnerId,
    pub rule: RuleId,
    pub kind_tag: crate::ast::KindTag,
    /// Full construct range in the snapshot (e.g. `0..5` for `*ABC*`), even across piece cuts.
    pub full_bounds: Bounds,
    /// Inner content range excluding outer syntax delimiters (e.g. `1..4` for `ABC`).
    pub content_bounds: Option<Bounds>,
    /// Opening syntax delimiter range (e.g. `0..1` for `*`, `0..2` for `# `).
    pub open_mark: Option<Bounds>,
    /// Closing syntax delimiter range (e.g. `4..5` for `*`, `None` for `# Heading` or unclosed fence).
    pub close_mark: Option<Bounds>,
    /// Delimiter lifecycle state (`Paired`, `Unclosed`, `Unmatched`, `Unresolved`).
    pub state: MarkState,
    /// Typed semantic attributes/metadata (`Heading.level`, `Link.destination`, `Callout.variant`,
    /// `TaskStatus`, `CodeBlock.language`, `Attributes`, unescaped literal when escaped).
    pub meta: RichMeta,
}
```

#### 2.4.2 "LSP as Source of Command" — Bidirectional Rich-Text Protocol

`markdown-core-lsp` exposes **one unified rich-editing command protocol** over
LSP, supporting both **Hybrid Live-Preview Rich Editors** (which retain Markdown
source while hiding/styling delimiters and rendering rich attributes) and
**Pure WYSIWYG / Command-Input Rich Editors** (where typing Markdown syntax like
`*ABC*` acts as an input command that transforms the range into rich formatted
text `ABC` with `Emphasis`).

##### A. Inbound: User Types Markdown Syntax -> LSP Emits Rich-Text Formatting Commands

When the editor sends `textDocument/didChange` (or requests
`textDocument/onTypeFormatting` on trigger characters `*`, `_`, `~`, `=`, `+`,
`^`, `` ` ``, `$`, `]`, `)`, `}`, ` `, `\n`), `LspEngine` computes
`new_snapshot.read_rich_delta(&old_snapshot, &diff)` in
`O(changed_pieces + log B)` and emits `markdownCore/publishRichFormatting`
(negotiated via `initializationOptions.richFormatting: true` or pullable via
`markdownCore/richFormattingRange`):

```rust
// packages/markdown-core-lsp/src/rich.rs

use serde::{Deserialize, Serialize};
use crate::position::LspRange;

/// Push notification (`markdownCore/publishRichFormatting`) and pull response
/// (`markdownCore/richFormattingRange`) emitted after every incremental `didChange`.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PublishRichFormattingParams {
    pub uri: String,
    pub version: i64,
    /// Incremental rich-span replacements covering only the touched tile parts & container headers.
    pub patches: Vec<RichPatch>,
    /// Discrete semantic formatting commands triggered by syntax transitions in this edit
    /// (e.g., typing the closing `*` of `*ABC*` transitioning `Unclosed -> Paired`).
    pub commands: Vec<RichFormatCommand>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RichPatch {
    /// Replaced range in the new document version.
    pub range: LspRange,
    /// Properly nested rich-format tree over `range` (never lossy flat 5-int semantic tokens!).
    pub nodes: Vec<RichSpanNode>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RichSpanNode {
    pub format: RichFormatKind,
    pub full_range: LspRange,
    pub content_range: Option<LspRange>,
    pub open_delimiter: Option<DelimiterSpan>,
    pub close_delimiter: Option<DelimiterSpan>,
    /// `Paired`, `Unclosed` (half-typed pending command, e.g. `*ABC`), `Unmatched`, `Unresolved`.
    pub mark_state: &'static str,
    /// Unescaped display literal when character escapes (`\*`) or HTML entities (`&amp;`) occur.
    pub display_text: Option<String>,
    pub props: RichProps,
    pub children: Vec<RichSpanNode>,
}

/// Discrete command emitted when typed Markdown syntax completes or modifies a rich construct.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "camelCase")]
pub enum RichFormatCommand {
    /// Triggered e.g. when user finishes typing `*ABC*`, `**ABC**`, `~~ABC~~`, `==ABC==`,
    /// `` `ABC` ``, `[ABC](https://example.com)`, `[ABC]{.highlight}`, etc.
    ApplyInlineFormat {
        format: RichFormatKind,
        full_range: LspRange,
        content_range: LspRange,
        content_text: String,
        open_delimiter: DelimiterSpan,
        close_delimiter: Option<DelimiterSpan>,
        props: RichProps,
        /// Ready-to-apply reverse-ordered LSP `TextEdit`s for pure WYSIWYG editors that
        /// consume Markdown delimiters and store rich attributes out-of-band.
        strip_delimiter_edits: Vec<LspTextEdit>,
    },
    /// Triggered when user types block command prefixes: `# `, `## `, `> `, `> [!NOTE] `,
    /// `- `, `1. `, `- [ ] `, `- [x] `, ```` ```rust ````, `$$`, `---`, `:::note`.
    ApplyBlockFormat {
        format: RichFormatKind,
        block_range: LspRange,
        content_range: Option<LspRange>,
        prefix_delimiter: DelimiterSpan,
        props: RichProps,
        strip_prefix_edits: Vec<LspTextEdit>,
    },
    /// Triggered when an edit breaks an existing paired construct (e.g. deleting closing `*` in `*ABC*`).
    RevertFormat {
        previous_format: RichFormatKind,
        affected_range: LspRange,
    },
}
```

##### Trace: User Types `*ABC*` Keystroke by Keystroke

| Step | Buffer Text | Core `Tape` State (`0..len`) | `markdownCore/publishRichFormatting` Output |
| --- | --- | --- | --- |
| 1–4 | `*ABC` | `Leaf(Delimiter { Open, Unclosed }, 0..1)` + `Leaf(Content, 1..4)` | `patches`: `[RichSpanNode { format: PendingEmphasis, full_range: 0:0..0:1, mark_state: "unclosed" }, PlainText(0:1..0:4)]`<br>`commands`: `[]` *(not yet closed; editor keeps `*ABC` visible as pending syntax)* |
| 5 | `*ABC*` | `Enter(Emphasis, 0..5)` -> `Leaf(Delimiter { Open, Paired }, 0..1)` + `Leaf(Content, 1..4)` + `Leaf(Delimiter { Close, Paired }, 4..5)` -> `Exit(Emphasis)` | `patches`: `[RichSpanNode { format: Emphasis, full_range: 0:0..0:5, content_range: Some(0:1..0:4), open_delimiter: Some(0:0..0:1, "*"), close_delimiter: Some(0:4..0:5, "*"), mark_state: "paired" }]`<br>`commands`: `[ApplyInlineFormat { format: Emphasis, full_range: 0:0..0:5, content_range: 0:1..0:4, content_text: "ABC", open_delimiter: (0:0..0:1, "*"), close_delimiter: Some((0:4..0:5, "*")), strip_delimiter_edits: [delete(0:4..0:5), delete(0:0..0:1)] }]` |

Both rich editor architectures work seamlessly from this **single** LSP response:
- **Hybrid Markdown Rich Editor (iOS/macOS/Android/Web Notebook)**: Applies
  `patches` to style `0:1..0:4` (`ABC`) with italic typography and folds
  `0:0..0:1` / `0:4..0:5` (`*`) whenever the selection leaves `0:0..0:5`.
- **Command-Input Pure Rich-Text Editor**: Listens to `commands` (or
  `textDocument/onTypeFormatting` + `command`), applies `strip_delimiter_edits`
  to remove both `*` characters, and applies `Emphasis` onto `"ABC"`.

##### B. Outbound: Rich Editor UI / Keybinding -> Grammar-Verified LSP Commands

All rich-editor mutations route through `workspace/executeCommand` (returning
`ExecuteCommandResult { workspace_edit, selection }`, and optionally applying via
`workspace/applyEdit`):

| Command Identifier | Arguments | Grammar-Verified Behavior (via `Snapshot::plan_command` + `ElementSpec::command`) |
| --- | --- | --- |
| `markdownCore.format.toggle` | `{ uri, range, format, props? }` | Toggles `emphasis`, `strong`, `strikethrough`, `mark`, `insertion`, `superscript`, `subscript`, `code`, `formula`, or `span` over `range`. Automatically selects `*` vs `_` when nested adjacent to punctuation (`*(_foo_)*`), splits across paragraph boundaries if `range` spans multiple blocks, escapes inner conflicting markers (or upgrades backtick fence length `` `` `` around `` ` ``), and **verifies** via dry-run parse that the target `ast::Kind` forms! |
| `markdownCore.format.wrapLink` | `{ uri, range, destination, title?, kind }` | Wraps or updates `Link`, `Embed`, `CrossLink`, or `Footnote` reference using `ElementSpec::spell` (angle-bracketing destinations with spaces/parens, escaping `\|` in table cells or cross-links). |
| `markdownCore.block.set` | `{ uri, range, blockKind, props? }` | Converts or toggles block type: `paragraph`, `heading` (`level: 1..=6`), `blockQuote`, `callout` (`variant`, `collapsed`, `title`), `bulletList`, `orderedList`, `taskList`, `codeBlock` (`language`), `formulaBlock`, `directiveBlock`. |
| `markdownCore.task.toggle` | `{ uri, position, nextStatus? }` | Cycles or sets task marker (`[ ]` <-> `[x]` / `[-]` / `[/]`) at the enclosing `ListItem` in `O(log B)`. |
| `markdownCore.edit.enter` | `{ uri, position, shift? }` | Computes exact `Enter` keystroke edits from `CursorContext`: continues `>`, callouts, bullet lists, incremented ordered lists (`1.` -> `2.`), and unchecked task items (`- [ ] `); on an **empty** list/quote line, breaks out of one container level cleanly! Also backs `textDocument/onTypeFormatting` (`ch = "\n"`). |
| `markdownCore.edit.indent` | `{ uri, range, direction }` | Indents or outdents list items / blockquotes while renumbering ordered peers and preserving tab-stop alignment. |
| `markdownCore.table.mutate` | `{ uri, position, op }` | `insertRowAbove`, `insertRowBelow`, `deleteRow`, `insertColumnLeft`, `insertColumnRight`, `deleteColumn`, `setColumnAlign`, `nextCell`, `prevCell` using `TileTree`'s `RowScan` & `CellStats`. |

#### 2.4.3 Incremental Cursor `Context`, 14-Kind `Slot`s, and Completion Engine (`G-LSP-4`)

Unlike the deleted C engine (`2026-10-23-lsp-completion-engine.md` D4), which had
to re-parse `source[0..cursor]` (`O(p)`) on every completion request because C's
batch AST discarded unfinished tokens, our single-tape incremental `Snapshot`
**already stores** `MarkState::Unclosed` delimiters and open container frames in
`PieceRecord`!

- **`Snapshot::context_at(byte)` runs in `O(log B + piece)`**:
  1. Locate `(tile, piece)` containing `byte` in `O(log B)`.
  2. Read enclosing open containers from `TileTree` (`path: Vec<NodeHead>`) ->
     `CursorContext.blocks`.
  3. Scan the single `PieceRecord`'s `TapeRec`s (and any open cross-piece
     `BracketBalance` / `LexState` summary from `TileStats`) surrounding `byte`:
     - Any finished construct (`Enter..Exit`) whose field range holds `byte`
       emits an active `Slot` with `closed: true` and exact `(before, after)`
       bounds.
     - Any `MarkState::Unclosed` / `MarkState::Unresolved` opener before `byte`
       whose open scope reaches `byte` (and is **not** inside an opaque finished
       `Code`, `Formula`, `Comment`, `Autolink`, or `Html` span!) invokes its
       owning `ElementSpec::semantic.slots` to emit an active `Slot` with
       `closed: false`, `before: slot_start..byte`, and `after: byte..field_end`.
- **All 14 Slot Kinds Supported**: `Dest`, `Anchor`, `Label`, `Footnote`, `Bib`,
  `Specimen`, `DirectiveName`, `AttrId`, `AttrClass`, `AttrRecord`,
  `CalloutVariant`, `CodeInfo`, `FrontmatterField`, `FrontmatterValue`, plus
  `TopicName` and slash-command triggers.
- **Oracle-Verified `spell_slot`**: Every completion candidate offered by
  `textDocument/completion` is formatted by the owning `ElementSpec`'s `spell`
  callback, appending missing closing delimiters when `!slot.closed` and placing
  the caret via snippet `$0` or `command` cursor positioning. Property tests
  verify that applying any completion produces an AST node of `slot.owner` with
  the requested semantic value.

#### 2.4.4 Full LSP 3.17 Feature Matrix & Per-Tile Incremental Caches (`G-LSP-5`)

| LSP 3.17 Capability | Backing `Snapshot` / `DocState` Mechanism | Asymptotic Complexity |
| --- | --- | --- |
| `didOpen` / `didChange` | `Session::open` / `Session::submit_edits` + `DocState::apply(&diff)` + `publishDiagnostics` + `publishRichFormatting` | `O(log N + touched_pieces)` per edit |
| `semanticTokens/{full, full/delta, range}` | Order-aware persistent `SumTree<PieceTokenSlice>` in `DocState`: each non-empty piece stores `head_token` (piece-relative offset/len/type/modifiers), `tail_token_rel` (piece-relative offset of its last emitted token), and `interior_u32s: Arc<[u32]>` (tokens `1..m` encoded strictly relative to the preceding token *within the same piece*, invariant under external edits!), with subtree summary `{ emitted_u32s, non_empty_pieces }`. On `full/delta`, for each dirty interval (including edits or deletions in **tokenless** pieces!), `DocState` locates via `non_empty_pieces > 0` in `O(log B)` both the preceding non-empty piece `P_pred` and the **first untouched successor non-empty piece `P_succ`**, recomputing touched pieces plus **`P_succ`'s 5-`u32` seam header `[deltaLine, deltaStartChar, ...]`** relative to the new end token before `P_succ` while reusing `P_succ.interior_u32s` untouched. Standard LSP `SemanticTokenTypes` legend with rich `SemanticTokenModifiers`. | `full/delta`: **`O((1 + |intervals|) log N + changed_pieces)`** (exact across successor seams & tokenless-piece edits; eliminates `O(T log N)` whole-doc re-encode!); `range`: `O(log B + range)` |
| `textDocument/completion` & `resolve` | `Snapshot::context_at` + `Snapshot::spell_slot` + `DocState` declaration index + host-fed workspace/bibliography index | `O(log B + piece + candidates)` |
| `definition`, `declaration`, `references` | `Snapshot::resolve_dest` + `DocState` symbol tables across **all 7 linkable namespaces**: `[ref]`, `[^footnote]`, `#heading-anchor` / `{#id}`, `#block-id#`, `[[CrossLink#Heading^block]]`, `[@cite]` / `(@specimen)`, `#topic` | `definition`: `O(log B + piece)`; `references`: `O(U log B)` |
| `prepareRename` & `rename` | Resolves symbol under cursor across all 7 namespaces, validates new name via `ElementSpec::spell` across every usage site (preserving case-folding / reference normalization), returns atomic `WorkspaceEdit` | `O(U log B)` |
| `documentLink` & `hover` | Includes `#anchor`, `[[CrossLink]]` (resolved against host workspace URI map), footnote preview body, heading section preview, reference target, citation metadata, and code/formula info | `O(log B + piece)` (`hover`), `O(L log B)` (`documentLink`) |
| `documentSymbol` & `workspace/symbol` | Full hierarchical outline: `Metadata`, `Heading` sections, `Callout`s, `CodeBlock`s, `FormulaBlock`s, `DirectiveBlock`s, `Table`s, `Reference`s, `Footnote`s; `workspace/symbol` searches across indexed workspace documents | `O(S log B)` |
| `codeAction` & `executeCommand` | Quick fixes for every diagnostic (`unresolved-reference` -> create `[id]: `, `unresolved-footnote` -> create `[^id]: `, `unclosed-fence` -> insert matching closing fence, `unclosed-delimiter` -> insert partner delimiter, `broken-anchor` -> fuzzy closest anchor, `duplicate-id` -> disambiguate suffix) + all §2.4.2 rich formatting & structural refactorings | `O(log B + piece)` |
| `onTypeFormatting`, `formatting`, `rangeFormatting` | `onTypeFormatting`: `\n` (`Enter` continuation/breakout) + closing command delimiters (`*`, `` ` ``, `]`, `)`, `}`); `formatting` / `rangeFormatting`: `Snapshot::format_markdown` canonical AST-preserving writer | `onType`: `O(log B + piece)`; `range`: `O(range)` |
| `selectionRange`, `inlayHint`, `codeLens`, `foldingRange`, `callHierarchy` | `selectionRange`: exact `Token -> Inline Content -> Whole Inline -> Block -> Container -> Heading Section -> Document` chain; `inlayHint`: resolved `[ref]` URLs & image dimensions; `codeLens`: reference/footnote/backlink counts; `callHierarchy`: incoming/outgoing `[[CrossLink]]` & `#anchor` graph | `selectionRange`: `O(log B + piece)` |
| `textDocument/diagnostic` (pull) & `publishDiagnostics` (push) | Unified `TileFlag`s from core + cross-reference checks (`unresolved-reference`, `unresolved-footnote`, `broken-anchor`, `duplicate-id`, `unused-definition`, `unclosed-fence`, `unclosed-delimiter`, `unmatched-delimiter`) | `O(F log B)` |
| Coordinates (`utf-8`, `utf-16`, `utf-32`) | Closes `G4` (`Unit::Utf32` in `TextStats`) and `G6` (`SourceText::line_end`); closes `G5` (`Feature::name` / `Feature::from_name` generated from `docs/specs/features.json`) | `O(log N)` |

#### 2.4.5 Zero-I/O Cross-Platform `LspEngine` & Platform Packages (`G-LSP-3`)

To run identically inside an iOS/macOS Swift app, an Android/JVM/Native Kotlin
app, a WebAssembly browser worker, and a desktop stdio editor without code
duplication:

1. **Core `LspEngine` (`packages/markdown-core-lsp/src/engine.rs`)**:
   - Pure synchronous state machine (`LspEngine::new()`, `LspEngine::handle_json(&mut self, msg: &str) -> EngineReply`, plus zero-serialization typed Rust API `LspEngine::apply_change`, `LspEngine::rich_formatting`, `LspEngine::execute_command`, `LspEngine::complete`, etc., and `Snapshot` reader cloning for off-thread concurrent read requests!).
   - Performs **zero** `std::fs`, network, or stdio I/O. Workspace peer file
     summaries (for cross-file `[[CrossLink]]`, `workspace/symbol`, and
     bibliography files) are fed through explicit host notifications
     (`markdownCore/didIndexWorkspaceFiles` / `workspace/didChangeWatchedFiles`).
2. **Thin Stdio CLI (`packages/markdown-core-lsp/src/main.rs` + `transport.rs`)**:
   - ~60 lines reading `Content-Length` frames from `stdin`, passing to
     `LspEngine`, and writing replies/notifications to `stdout`.
3. **C ABI & WASM Bridge (`packages/markdown-core-lsp/include/markdown_core_lsp.h`)**:
   - Clean 6-function handle API (`markdown_core_lsp_open`,
     `markdown_core_lsp_close`, `markdown_core_lsp_send`,
     `markdown_core_lsp_take_outbound`, `markdown_core_lsp_alloc`,
     `markdown_core_lsp_free`) linked into the Apple `xcframework`, Kotlin
     JNI/Native libraries, and ES WebAssembly module.
4. **Idiomatic Platform LSP & Rich-Command Bindings**:
   - **Swift**: `MarkdownCoreLSP` product/target (`LSPServer`, typed
     `RichFormatCommand`, `RichSpanNode`, `CompletionItem`, `WorkspaceEdit`).
   - **Kotlin Multiplatform**: `com.nouprax.markdown.core.lsp` (`LspServer` across
     Android, JVM, macOS arm64, Linux x64).
   - **ECMAScript / TypeScript**: `@nouprax/es-markdown-core/lsp` (`LspServer`
     over shared WASM runtime for Node.js and browsers).

---

### 2.5 Legacy Retirement Map and Mechanical Verification Gates

Per `AGENTS.md` (*"Remove superseded paths rather than leaving parallel legacy
and replacement mechanisms"*), the target end-state deletes every superseded
module and enforces every invariant mechanically in CI:

#### 2.5.1 Superseded Code Scheduled for Complete Removal

| Retired Path / Symbol | Replaced By |
| --- | --- |
| `src/parser.rs` (`parser::parse`, `ParseState` dual `Definitions`) & `src/oracle.rs` | `src/kernel/*` + `Session::open` (`DialectProfile` dispatch). Reference conformance checked against the 4,199 frozen AST fixtures and 676 upstream examples. |
| `src/subtokenize.rs` & `driver::resolve_nested_links` | Single-pass kernel inline phase runner over `BlockProbe`-emitted host ranges. |
| `src/resolve.rs` (`resolve::Name` + `EditMap` event-vector splicing) | `InlineHooks::pair` (`PairArena`) and `BlockHooks::settle`. |
| `src/state.rs` (`state::Name` mutual construct steps) & `src/choice.rs` hardcoded index maps | `DialectProfile::phase_table` (`PhaseTable` compiled from `ElementSpec` DAG). |
| `src/tokenizer.rs` (65+ syntax-specific fields) & `src/event.rs` (~235 untyped `Event` tags) | Stateless `RopeCursor` + `Kernel` + 16-byte `TapeRec` + element-private `ElemState`. |
| `src/to_ast.rs` dual compilers (`Compiler` `L80–2780` + `compile_tile_items` `L2783–3928`) | `ElementSpec::semantic.lower` over `TapeRec` (`session/drive.rs`). |
| `TileRecord::{block_events, rel_items, alone}` & `InlineData::sub_events` & `Hull::bond` | Single `PieceRecord { tape: Arc<[TapeRec]>, aux: Arc<TapeAux>, ... }` + parameterized closer monoids (`ticks_1_to_64`, `LargeTickIndex`, `RawDestScan`, `StopByteMask`) & two-view veiling. |
| `OrderKey(Vec<u64>)` & flat `DefSlot::{candidates, dependents}: Vec<...>` (`session/index.rs:16–148, 250–254`) | Fixed 12-byte `OrderStamp { bucket: BucketId, local_tag: u64 }` + de-amortized `BucketTags` + persistent balanced `CandidateTree` (`O(log B)` worst-case, zero cardinality branches). |
| `Finder::sweep` (`O(B_container)`), `PER_TILE = 1200` / `LISTED` in `check-rust-sublinear.mjs`, and `G8` exception in `markdown-core-lsp/tests/locality.rs` | `EditDiff::containers: Vec<ContainerDelta>` (`O(changed_containers)`). |
| Manual share stitchers in `markdown-core-lsp` (`facts::whole`, token-probing, `features::joins`, `features::label_at`) | `Snapshot::tile_read_in` (`TilePart` with core-computed `WholeConstruct` bounds). |

#### 2.5.2 Mechanical CI Gates Protecting the Target Invariants

1. **Callback-Only Element Isolation Gate (`tests/modules.rs` extension)**:
   - Every file under `src/element/*.rs` (except `mod.rs` and `spec.rs`) may
     import **only** `crate::ast::*`, `crate::element::spec::*`,
     `crate::kernel::{cursor::*, tape::*}`, `crate::session::profile::*`,
     `crate::session::index::{DefKey, DefRecord}`, `crate::session::{MarkRole,
     MarkState}`, and `crate::util::*`.
   - Any cross-import `crate::element::<a_construct>` inside
     `src/element/<b_construct>.rs`, or any import of `crate::element::<concrete>`
     inside `src/kernel/*` or `src/session/*` (outside `element::ALL` registration),
     **fails compilation / `cargo test --test modules`**.
2. **Zero-Exemption Sublinear Callgrind Gate (`scripts/correctness/check-rust-sublinear.mjs`)**:
   - `LISTED` and `PER_TILE` are removed (`WIDE_RATIO_MAX = 1.5` at `10×` size
     for **every** shape without instruction subtraction).
   - New mandatory shapes added at `"start"`, `"middle"`, and `"end"`:
     - `repeated-bof-insert` and `repeated-midpoint-insert` (256 sequential
       insertions at byte `0` and at one interior midpoint `(A, B)`, proving
       zero `OrderStamp` degradation);
     - `duplicate-def-winner-edit` (`N` duplicate `[dup]: /url_i` definitions,
       deleting, inserting, and modifying the winning definition with `0` and
       `1` dependent references, proving strict `O(log B)` `CandidateTree`
       updates with zero cardinality fast-path reliance);
     - `fenced-info-edit` (editing ` ```rust ` -> ` ```ts ` on a `10,000`-line
       fenced block);
     - `callout-header-edit` and `trailing-anchor-attach` (`#id#` on a
       `10,000`-line list/callout);
     - `wide-table-head-pipe` and `wide-table-body-pipe` at `40,000` cells;
     - `long-dest-line`, `long-attr-line`, and `long-wide-backtick-code`
       (`40,000`-byte link URL, attribute block, and `> 64`-backtick inline code
       span opener/closer edits);
     - `loose-end-paragraph` (`10,000`-line paragraph with unmatched `[` / `*`
       lines);
     - `eof-append-under-unclosed` (appending at EOF after unclosed `> %%` and
       fenced blocks);
     - `SPREAD` long-line gates enforce **max single-position ratio `<= 1.5×`** in
       addition to the 16-position sum!
3. **Rich-Command & Completion Oracle Property Suite (`packages/markdown-core-lsp/tests/commands.rs`)**:
   - **Inbound Command Invariant**: Typing any of the 43 canonical constructs
     character-by-character via `didChange` emits `ApplyInlineFormat` /
     `ApplyBlockFormat` at the exact closing keystroke where the construct
     forms; applying `strip_delimiter_edits` yields `content_text`, and the
     accumulated `RichPatch` tree equals a fresh `richFormattingRange` over the
     full document at every step.
   - **Outbound Command Invariant**: For every formatting/structural command
     (`toggle`, `wrapLink`, `block.set`, `task.toggle`, `edit.enter`,
     `table.mutate`) across all 16 adversarial document shapes and UTF-8 /
     UTF-16 / UTF-32 encodings, applying the returned `WorkspaceEdit` and
     re-parsing produces the exact target `ast::Kind` while leaving unrelated
     blocks byte-identical; toggling an idempotent inline format twice restores
     semantic equivalence.
   - **Single-Element Extensibility Proof Test (`tests/extensibility.rs`)**:
     Registers a synthetic custom `ElementSpec` (both block and inline hooks +
     slot + spell + command) into a `ProfileBuilder` without modifying any core
     or LSP file, and verifies incremental parsing, `O(log B)` edits, LSP
     completion, semantic tokens, and `publishRichFormatting` end-to-end.
