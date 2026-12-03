# Editor Integration Architecture

Status: proposed design for review. Nothing in this document is implemented
yet. It extends [the incremental engine](incremental-engine.md) and does not
change the [canonical AST contract](../specs/canonical-ast.md) or the
[MCB4 wire format](wire-format.md) except where a section says so.

## 0. Purpose and scope

A WYSIWYG editor and its projection layer need seven properties from the
parser. This document fixes, for each one, which layer owns the state, which
interface exposes it, and which tests prove it is done and that the code keeps
to this architecture.

| # | Requirement | State at `main` `f53176ab` | Evidence |
| --- | --- | --- | --- |
| R1 | Lossless, gap-free byte ownership; delimiter ranges separate from content ranges | Missing | `ast::Node` has one `span` (`src/ast.rs:25-27`). Prefixes `>`, `-`, continuation indentation, `**`, `[`, `](y)` belong to no leaf node (probe). The event stream is lossless but private (`mod event`). |
| R2 | `(range, new_text)` edits return the changed block ranges | Partial | `Session::submit_edits` returns `EditDiff` with tile owners (`src/session/mod.rs:160, 474`). No per-tile node access: `Snapshot::materialize_ast` is whole-document `O(n)` (`mod.rs:338`). Reference-presence changes report hosts only in `semantic_owners` although their nodes changed (probe: `replaced = 0, semantic = 50`). |
| R3 | Half-typed input is tolerated; unclosed delimiters are distinguishable from literal text | Partial / missing | Unclosed inline syntax stays inside its host (`incremental-engine.md` §3.3). Unpaired attention runs are renamed `Data` (`src/construct/attention.rs:404-412`), unmatched brackets likewise (`src/construct/label_end.rs:532-534`), and `data::resolve` merges them with text: the distinction is erased before any consumer sees it. |
| R4 | Non-local dependencies: reference definitions, fence open/close | Met, with one exception | `RelationIndex` dirties remote hosts; fence replay runs until convergence; incremental result equals `oracle::baseline_parse` (probe and `tests/edits.rs`). Exception: edits touching frontmatter take a whole-document fallback (`FallbackReason::RootEnvelope`, `src/session/driver.rs:283-291`). |
| R5 | Delimiters next to punctuation (CJK text and LLM output alike) | Strict CommonMark only | `flanks` applies the CommonMark punctuation clauses (`attention.rs:448-461`). `**Note:**text`, `**"quoted"**word`, `**Warning!**Do this`, `这是**“引号”**文字`, `**（括号）**后`, `**加粗。**然后` all stay literal text. |
| R6 | Immutable `(version, rope, tree)` snapshots for background threads | Met, rope not exposed | `Snapshot` is `Send + Sync` (`tests/edits.rs:160`, compile-time probe). The rope is reachable only through `slice`, `text` and `scope_of`. The rope has fixed height 3 and rebuilds its root vector on every commit (`src/session/text.rs:800-855`), which is `O(n / 64 KiB)`, not `O(log n)`. |
| R7 | Offset units; byte to UTF-16 conversion in the rope | Partial | Edits may be given in UTF-16 (`text.rs:682`) and `scope_of` gives UTF-16 columns. There is no `byte_to_utf16`, the rope is not public, and `EditDiff` plus its wire encoding are bytes even when the session unit is UTF-16 (`src/wire.rs:60`; probe: UTF-16 insert at 3 is reported at byte 7). |

Non-goals:

- Changing CommonMark or Markdown Core parse results to make typing look
  stable. The parse of every prefix stays the specified parse. Stability for
  the editor comes from exposing more information (R3), not from changing
  semantics.
- Exposing the new views through Swift, Kotlin and ES in the first phases.
  The Rust surface lands first (§8, phase 7 covers bindings).
- Rendering or layout. The core reports what changed; the projection layer
  decides how to redraw.

## 1. Layers and ownership

One piece of state has one writer. Readers never mutate, cache through
interior mutability, or call back into a writer.

| Layer | Module | Owns (sole writer) | Reads | Never |
| --- | --- | --- | --- | --- |
| L0 Text | `session::text` (`TextStore`, `PositionMap`) | Bytes, line breaks, per-node `(bytes, utf16, breaks)` summaries, every unit conversion | — | Knows about syntax |
| L1 Block | `session::tree` (`BlockTree`, `BlockRecord`) | Tiles, checkpoints, container frames, tile-relative **block events** | L0 | Resolves inline syntax |
| L2 Inline | `session::tree::InlineData` produced by the inline runner | Per-host resolved **inline events**, including delimiter state (§3) | L0, L3 (probe only) | Spans hosts |
| L3 Relation | `session::index` (`RelationIndex`) | Definition candidates and winners, host dependents, `OwnerId → OrderKey` | L1, L2 summaries | Parses |
| L4 Transaction | `session::driver` | The only code that builds a `DriverState`; produces `Snapshot` and `EditDiff` | L0–L3 | Is reachable from a view |
| L5 Views (new) | `session::view` | Nothing persistent. Pure functions `Snapshot → TextView / tokens / tile nodes` | L0–L3 of one snapshot | Mutates, allocates shared caches, calls the driver, counts parse work |
| L6 Edge | `wire`, `ffi`, bindings | Encoding only; converts outbound offsets to the session unit by calling L0 through `TextView` | L5 | Does its own UTF-16 arithmetic |

The canonical AST (`ast::Node`) stays a projection of L1 + L2 + L3. The new
token view (§2) is a second projection of the same events. Neither is a
source of truth, and neither is stored.

Dependency direction is strictly downward in the table: `view` may import
`text`, `tree`, `index`; `driver` may not import `view`; `text` imports none of
them. §7.1 turns this into a test.

## 2. R1: Lossless tokens and delimiter ranges

### 2.1 Model

Every byte of a snapshot belongs to exactly one **token**. Tokens are the leaf
events that the block and inline layers already store; the view only
classifies them.

```rust
pub struct Token {
    pub bounds: Bounds,          // absolute UTF-8 bytes
    pub class: Class,
    pub owner: TokenOwner,
}

pub enum Class {
    Content,                     // text the node presents
    Delimiter(Delimiter),        // syntax the node hides or styles
    Prefix,                      // container continuation: `>`, list marker, container indentation
    Space,                       // insignificant whitespace, line endings, blank lines
    Literal,                     // marker-like bytes the grammar rejected (§3)
}

pub struct Delimiter {
    pub side: Side,              // Open, Close, or Inner (e.g. `](` of a link)
    pub state: MarkState,        // §3
    pub partner: Option<Partner>,
}

pub enum Partner {
    Local(u32),                  // index of the matching delimiter in this tile's tokens
    Container(u16),              // the opposite fence of the container at this depth, in another tile
}

pub enum TokenOwner {
    Node(u32),                   // pre-order ordinal of a node inside this tile's node list (§4)
    Container(u16),              // depth in the tile's container path: prefixes of an open container
    Tile,                        // bytes outside every node: blank lines between blocks, leading or
                                 // trailing whitespace, a whitespace-only document
}
```

`TokenOwner::Tile` exists because full coverage must not depend on the
canonical AST: the document span ends at its last content (§2.3), and a
whitespace-only document has no content node at all. Those bytes are `Space`
tokens owned by their tile, never by a fabricated node.

`TokenOwner::Container(depth)` is deliberate. A quote prefix on line 500
belongs to a container that opened in an earlier tile; naming that container
by depth, not by the opening tile's `OwnerId`, means replacing the opening
tile does not invalidate the prefix tokens of every later tile. This keeps
R1 compatible with locality.

`partner` gives linked deletion: deleting one `**` lets the editor find and
delete the other without reparsing. Inline pairs are always in one host, so
`Local`. Block delimiters (fences, `$$`, `:::`, comment blocks) open and close
in different tiles, so the opener and closer each name the container depth,
and `Snapshot::partner_of(tile, token)` resolves it in `O(log B)`: the
container's bounds come from `container_bounds`, its first and last tiles from
`tile_at_byte`, and the fence token is the first or last `Delimiter` token of
that tile.

### 2.2 Derivation

- Each event `Name` gets exactly one `Class` in an exhaustive `match`, the same
  pattern as `Name::role` (`src/event.rs:4034`). A new event name does not
  compile until it is classified.
- Tokens come from `BlockRecord::block_events` and each host's
  `InlineData::sub_events`, shifted by the tile start. No byte is rescanned
  and no rule runs; the view increments no parse counter.
- A gap between leaf events is a tokenizer defect. It is fixed in the
  construct that left the gap, not filled by the view.

### 2.3 Interface (`Snapshot`, all `O(log B + tile)`)

```rust
impl Snapshot {
    pub fn tile_index_of(&self, owner: OwnerId) -> Option<usize>;      // O(log B)
    pub fn tile_at_byte(&self, offset: usize) -> Option<usize>;        // O(log B)
    pub fn tile_tokens(&self, tile: usize) -> Vec<Token>;              // tokens partition the tile
    pub fn tile_nodes(&self, tile: usize) -> TileNodes;                // §4
}
```

The canonical AST is unchanged, including its documented choice that the
document range ends at its last content. Full coverage is a property of the
token view: tile ranges partition `[0, len)`, and each tile's tokens
partition the tile.

## 3. R3: Half-typed input and delimiter state

### 3.1 States

One rule decides the state of every marker in every construct:

| `MarkState` | Meaning | Examples |
| --- | --- | --- |
| `Paired` | Formed its construct with a partner | both `**` in `a **b**` |
| `Unclosed` | Could open, and the attempt reached the end of its host (or, for block syntax, the end of the document) without a byte rejecting it | `**` in `a **b`; `` ` `` in ``a `x``; `[`, `](` in `a [l](u`; an unclosed fence |
| `Unmatched` | Could close (or open) by flanking, but resolution left no partner before the host ended with a rejecting context | `**` in `b** c` |
| `Unresolved` | Brackets balanced, but neither a resource nor a winning definition exists | `[`, `]` in `a [l]` with no `[l]:` |

Bytes that look like markers but were rejected by a byte or by flanking
(`a ** b`, an escaped `\*`) are `Class::Literal`, not delimiters.

The distinction "ran out of input" versus "rejected by a byte" is uniform, and
it is recorded as an explicit outcome, not derived from how far an attempt
read. A read extent cannot tell them apart: `[x](u "t"x` reads to the host
end but is rejected by the final `x` where `)` is required (`resource_end` in
`label_end.rs`), and no further input can repair it. Every failed attempt
therefore reports one of:

```rust
pub enum Miss {
    Exhausted,                 // input ended while the construct could still complete
    Refused { at: usize },     // this byte made completion impossible
}
```

`StepOutcome::NoMatch` gains this field beside `failed_read_end`. `Exhausted`
marks the opener `Unclosed`; `Refused` makes its bytes `Literal`. (The names avoid letters `tests/names.rs` forbids.) A construct
that cannot tell yet is a defect in that construct, caught by A3.3.

### 3.2 Ownership and AST invariance

- The inline layer (L2) records the state on the events themselves, as new
  event names whose `Role` is `Inline::Data`. `attention`, `label_end` and the
  raw-text constructs stop renaming unpaired markers to plain `Data`.
- AST compilation joins adjacent data-role events into one `Text`, so the
  canonical AST and MCB4 output stay byte-identical (acceptance A1.4).
- `Unresolved` is the only state that depends on L3. Its hosts are already
  recorded as dependents of the probed `DefKey`, so a definition appearing
  later re-runs exactly those hosts (R4).

### 3.3 What stays as specified

`a **b` (text) → `a **b*` (`Text("a *") + Emphasis`) → `a **b**` (`Strong`) is
the specified parse of each prefix. The core does not hide it. The token view
reports `**` as `Unclosed`, then the outer `*` as `Unclosed` and the inner as
`Paired`, then both `Paired`, so the editor can keep the markers visible
while the cursor is inside an unclosed run. Every such change is confined to
one host tile (A3.2).

## 4. R2: Changed ranges and per-tile nodes

### 4.1 One change model

`EditDiff` currently splits changes over four lists whose meanings overlap
(a host reparsed because a definition appeared is only in `semantic_owners`).
It becomes one list:

```rust
pub struct EditDiff {
    pub base_revision: Revision,
    pub new_revision: Revision,
    pub text_edits: Vec<CommittedEdit>,
    pub tiles: Vec<TileDelta>,             // ordered by new position, then old
}

pub struct TileDelta {
    pub owner: OwnerId,
    pub old: Option<Bounds>,               // None: inserted
    pub new: Option<Bounds>,               // None: removed
    pub causes: Causes,                    // bit set
}

pub enum Cause { Text, Structure, Reference, Container }
```

- `Text`: bytes inside the tile changed.
- `Structure`: the tile's nodes or tokens changed (implies a relayout).
- `Reference`: a definition winner or presence changed for one of its hosts.
- `Container`: a property of an enclosing container that the tile renders
  changed (list `tight`, table columns, or the opener's `anchor` /
  `attributes`), without the tile's own bytes changing.

A tile not listed is unchanged except for a shift given by `text_edits`. The
diff is **complete** (every tile whose `tile_nodes` or `tile_tokens` differ
from the previous revision, after shifting, is listed) and **tight** (a listed
tile without `Structure` or `Container` really is unchanged apart from
`Text` / `Reference` metadata). Both are checked against a fresh parse (A2).

This replaces `removed_owners`, `inserted_owners`, `replaced_owners` and
`semantic_owners`; the old lists are removed, not kept beside it. The MCB4
diff message changes accordingly (decision D2).

### 4.2 Per-tile nodes

```rust
pub struct TileNodes {
    pub bounds: Bounds,
    pub path: Vec<ContainerHead>,          // enclosing containers, outermost first
    pub nodes: Vec<Node>,                  // complete nodes this tile contributes, absolute spans
    pub piece: Option<LeafPiece>,          // this tile's share of a leaf split across tiles
}

pub struct LeafPiece {
    pub bounds: Bounds,                    // the tile's lines of the leaf, absolute
    pub literal: String,                   // those lines after container prefixes and fence indentation
}

pub struct ContainerHead {
    pub props: ContainerProps,             // typed state the tile needs to render
    pub anchor: Option<String>,            // the container node's anchor
    pub attributes: Attributes,            // the container node's attributes
    pub opener: Option<Bounds>,            // present when this tile opens it
}

pub enum ContainerProps {
    Callout { variant: Option<String>, collapsed: Option<bool> },
    List { flavor: Flavor, start: Option<u64>, delimiter: Option<Delimiter>, tight: bool },
    ListItem { status: Option<Status> },
    Table { columns: Vec<Flow> },
    CodeBlock { info: Option<String>, language: Option<String>, closed: bool },
    FormulaBlock { closed: bool },
    Footnote { label: Option<String> },
    Directive { name: String },
    Definition { compact: bool },
}

impl Snapshot {
    pub fn container_bounds(&self, tile: usize, depth: u16) -> Option<Bounds>; // O(log B)
}
```

Fenced code and formula blocks are leaves in the canonical AST, but the block
tree splits them into one tile per line (`CodeFencedStart` /
`CodeFencedPiece` in `session/tree.rs`). In the tile view they appear as the
innermost `ContainerHead` (`CodeBlock` or `FormulaBlock`) plus a `LeafPiece`
holding only that tile's lines, so an interior tile is redrawn in
`O(log B + tile)` without materializing the whole block. The canonical node's
`literal` is the concatenation of its pieces in order.

`ContainerProps`, `anchor` and `attributes` together carry exactly the fields
of the matching canonical node that are not children (for example a fence's
`.numberLines startFrom="10"` or a directive's `.box role="note"`), so a tile reported with `Cause::Container` (list
`tight` flipped, table columns realigned, fence closed) can be redrawn from
`tile_nodes` alone. Properties decided by the whole container (`tight`,
`columns`, `closed`) come from the block-tree summaries that already compute
them (`ListRun`, `outer_table_span`, `outer_code_span`), in `O(log B)`.

`TileNodes` is built from `BlockRecord::rel_items` and the tile's hosts only.
Container spans come from the block-tree summaries (`outer_list_span`,
`outer_table_span`, `outer_code_span` generalize into `container_bounds`).
The projection layer redraws exactly the tiles in `EditDiff::tiles`.

`OwnerId → OrderKey` lives in L3 as a persistent map updated only for created
and removed owners, so `tile_index_of` is `O(log B)`.

## 5. R4: Non-local dependencies

The existing mechanism stays: definitions and their dependent hosts in L3;
fence, HTML block, formula, directive and comment openings carried in
`CheckpointState` until replay converges. This design adds three obligations:

1. Every non-local effect is reported through `TileDelta` causes (§4), so
   the projection layer needs no knowledge of Markdown semantics to know what
   to redraw.
2. Frontmatter is handled like any other opening construct whose state is in
   the checkpoint. `FallbackReason::RootEnvelope` is removed; the only
   remaining whole-document pass is a profile switch.
3. The reparse range after opening or closing a construct is exactly the
   interval whose parse changed, plus the convergence tile. Over-extension is a
   defect measured by A4.

Costs that are inherent to the language and accepted: opening an unclosed
fence or HTML block costs the bytes up to the next convergence point (often
end of document); adding or removing a definition costs its dependent hosts.

## 6. R5, R6, R7

### 6.1 R5: Delimiters next to punctuation

#### The problem is the punctuation clause, not CJK

CommonMark decides whether a run like `**` can open or close from its two
neighbours. A run is left-flanking (may open) when the next character is not
whitespace **and**, if that next character is punctuation, the previous one is
whitespace or punctuation; right-flanking is the mirror image. The
punctuation clause is what fails here: a closing `**` preceded by `:` `"` `!`
`。` `”` `）` and followed directly by a letter or ideograph is not
right-flanking, so the run never closes.

The failures are the same in Latin and CJK text:

| Input | CommonMark | Cause |
| --- | --- | --- |
| `**Note:**text` | literal | `:` before, `t` after the closer |
| `**"quoted"**word` | literal | `"` before, `w` after |
| `**Warning!**Do this` | literal | `!` before, `D` after |
| `这是**“引号”**文字` | literal | `”` before, `文` after |
| `**加粗。**然后` | literal | `。` before, `然` after |
| `**（括号）**后` | literal | `）` before, `后` after |

CJK text hits it constantly because it has no spaces to satisfy the clause,
and LLM output hits it because models put the colon or quote inside the
markers and omit the space. The rule has been disputed for that reason on
talk.commonmark.org ("Emphasis and East Asian text", "Bold failure in Chinese
sentence…"). Treating this as a CJK extension would fix the third block and
leave the first.

#### Options, measured

I prototyped each rule in `flanks` on a scratch build (reverted, not part of
this change) and ran the existing suites against the core profile:

| Rule | Fixes Latin cases | Fixes CJK cases | CommonMark spec examples changed (of 652) | Project fixtures changed (of 4,199) |
| --- | --- | --- | --- | --- |
| Strict (today) | no | no | 0 | 0 |
| East Asian only: drop the clause when either neighbour is CJK (approximation of the [CJK-friendly specification](https://github.com/tats-u/markdown-cjk-friendly)) | no | yes | 0 | 0 |
| **Loose: drop the punctuation clause; whitespace alone decides** | yes | yes | 6: examples 352, 354, 368, 369, 380, 392 | 15: 5 `spec.txt`, 5 `coverage.txt` fuzz cases, 3 `dialect-insertion.txt`, 1 `dialect-marks.txt`, 1 `dialect-directives.txt` |

What Loose changes in the CommonMark examples:

- 352 `a*"foo"*`, 380 `a**"foo"**`, 354 `*$*alpha.`, 368 `*(*foo)`, 392
  `**(**foo)`: the spec keeps these literal; Loose makes them emphasis. These
  are the same shape as `**Note:**text`, which is the point.
- 369 `*(*foo*)*`: the spec nests `<em>(<em>foo</em>)</em>`; Loose pairs the
  first two and the last two (`<em>(</em>foo<em>)</em>`). This is the one
  real loss: nesting the same marker directly against punctuation.

#### The underscore word rule

`_` has a second, independent restriction (CommonMark emphasis rules 2, 4, 6
and 8; `Flank::Bound` in `attention.rs`): a run that is both left- and
right-flanking may open only if preceded by punctuation and close only if
followed by punctuation. It keeps `snake_case_name` from becoming emphasis.
Ideographs, kana and Hangul are neither whitespace nor punctuation, so every
`_` run between two CJK characters is "inside a word": `__中文__文字`,
`テキスト__強調__です`, `한국어__강조__입니다` all stay literal, under every
option above, because no punctuation is involved.

Measured option (same scratch method): in the `_` tie-break, treat an East
Asian neighbour on the outer side like punctuation. That is, a both-flanking
`_` run may open when the character before it is East Asian, and may close when
the character after it is East Asian.

| Rule for `_` | `__中文__文字` | `snake_case_name`, `1_000_000`, `foo_中文_bar` | CommonMark examples changed | Project fixtures changed |
| --- | --- | --- | --- | --- |
| Strict (today) | literal | literal | 0 | 0 |
| East Asian outer side counts as a boundary | strong | literal | 0 | 0 |
| The above together with Loose flanks | strong | literal | the same 6 as Loose alone | the same 15 as Loose alone |

The underscore change would add no CommonMark or fixture divergence, but it
turns intraword underscores between CJK characters (`中_文_字`,
`文_件_名.txt`) into emphasis.

**Decision: not adopted.** `_` emphasis is rarely used in Markdown because of
exactly this ambiguity and its ergonomics; `*` and `**` cover the need. The
`_` word rule stays as CommonMark specifies, and the formatting-command layer
always emits `*` / `**`.

#### Design

- One dialect feature, `Feature::LooseFlanks` (named to pass
  `tests/names.rs`). When on, left-flanking is "next character is not
  whitespace" and right-flanking is "previous character is not whitespace".
  Runs between punctuation and a non-space become both-flanking; the existing
  delimiter-stack pairing and the rule of three decide them. The `_` word rule
  (`Flank::Bound`) is unchanged and still uses the punctuation class.
- It lives only in `flanks`, so every family that uses it (`*`, `_`, `~~`,
  `~`, `^`, `==`, `++`) follows the same rule. No second flanking path, no
  per-script table.
- It is configurable through `DialectProfile`, like every other feature:
  `DialectProfile::commonmark()` never enables it; whether `core()` enables it
  by default is decision D1. Switching it in a live session is a profile
  switch (one whole-document pass, already supported).
- The six CommonMark examples are named in `docs/specs/dialect/emphasis.md`, so
  `tests/upstream.rs` keeps passing only if exactly those differ. The 15
  project fixtures are re-reviewed and their expected output updated in the
  same PR.

#### Trade-off for the formatting-command layer

- Inside Markdown Core, the command layer needs no fallback for punctuation:
  wrapping `Note:` or `“引号”` in `**` always parses as strong.
- Text written this way renders literally in strict CommonMark renderers
  (GitHub, most static-site tools). If documents are exported to such
  renderers, the exporter must normalize: move the edge punctuation outside
  the markers or escape-and-wrap. That is an export concern and is listed as a
  follow-up, not part of the parser.
- Nesting the same marker against punctuation (`*(*foo*)*`) changes meaning.
  The command layer avoids producing it by using the other marker for the
  inner level (`*(_foo_)*`), which parses the same under both rules.

### 6.2 R6: Snapshots and the rope

```rust
impl Snapshot {
    pub fn revision(&self) -> Revision;
    pub fn text_view(&self) -> TextView<'_>;
}

pub struct TextView<'a> { /* borrows the snapshot's TextStore */ }

impl TextView<'_> {
    pub fn len(&self, unit: Unit) -> usize;                                   // O(1)
    pub fn chunks(&self, bounds: Bounds) -> impl Iterator<Item = &str>;       // zero copy
    pub fn slice(&self, bounds: Bounds) -> String;
    pub fn line_at(&self, offset: usize) -> usize;                            // O(log n)
    pub fn line_start(&self, line: usize) -> usize;                           // O(log n)
    pub fn to_unit(&self, byte: usize, unit: Unit) -> Result<usize, SessionError>;   // O(log n)
    pub fn to_byte(&self, offset: usize, unit: Unit) -> Result<usize, SessionError>; // O(log n)
}
```

- `TextStore` becomes a height-generic persistent B-tree: commit costs
  `O(k log n)` for `k` edits instead of rebuilding the root vector, and every
  lookup is `O(log n)` at any size.
- A `Snapshot` is `(Revision, Arc<DialectProfile>, Arc<DriverState>)`; clone is
  `O(1)`. Session state contains no `Cell`, `RefCell`, `Mutex`, `RwLock`,
  `OnceCell` or `static mut`.
- Dropping a snapshot frees only nodes no other revision shares, and is safe
  on any thread, so hosts can drop old revisions off the UI thread.

### 6.3 R7: Units

- L0–L5 use UTF-8 bytes only. `Unit` appears in exactly three places: edit
  input (`submit_edits_in_unit`), `TextView` conversions, and the edge (L6).
- The wire and FFI encoders convert every outbound offset (`EditDiff`,
  tokens, tile bounds) to the session unit through `TextView`. Old-coordinate
  offsets use the base snapshot's view and new ones the new snapshot's view;
  the transaction keeps both, so the encoder needs no extra state.
- Rust callers that want UTF-16 call `TextView::to_unit` themselves; the Rust
  API never mixes units in one value.

### 6.4 Dialect configuration on every platform

Today only Rust can choose a dialect: `Session::open(source, profile)` takes a
`DialectProfile` (`FeatureSet` plus the rule registry, `session/profile.rs`),
but the C ABI always opens `DialectProfile::core()` (`src/ffi.rs:111`) and the
bindings document "nothing to configure". Features such as `LooseFlanks` are
therefore only real for Rust callers. This section makes the configuration a
public, cross-platform contract.

Model: a profile is a named base plus explicit toggles.

```rust
pub enum Base { Core, CommonMark }               // predefined profiles

pub struct ProfileChoice {
    pub base: Base,
    pub enable: FeatureSet,                       // added to the base
    pub disable: FeatureSet,                      // removed from the base
}

impl DialectProfile {
    pub fn from_choice(choice: &ProfileChoice) -> Result<Self, ProfileError>;
}
```

- `Base::Core` is today's full Markdown Core dialect, including `LooseFlanks`
  if D1 is accepted. `Base::CommonMark` is strict CommonMark 0.31.2 with every
  optional feature off.
- Toggles are validated by the existing `ProfileBuilder::build`
  (`AbsentRequired`, `OrderLoop`, `UnorderedConflict`), so an invalid
  combination fails at open with a typed error on every platform, never
  silently.
- `Feature` gets a stable numeric code (`u16`, never reused). The C ABI takes
  `(base: u8, enable: *const u16, enable_len, disable: *const u16,
  disable_len)`; MCB4 gains a profile-error status that carries the
  `ProfileError` variant and the feature codes it names.
- Swift, Kotlin and ES expose the same shape idiomatically
  (`Profile.core.enabling(.tables).disabling(.citations)` and equivalents),
  generated from one feature table so the three lists cannot drift.
- `Session::set_profile` is exposed the same way. It is a whole-document
  pass (`FallbackReason::ProfileSwitch`), the one allowed fallback.
- Custom rules (`ProfileBuilder::register_rule`, `RuleSpec::custom_inline` is a
  Rust `fn` pointer) stay Rust-only; they cannot cross the C ABI safely.
- `ProfileId` is part of every snapshot, and the token view, tile nodes and
  diffs are defined per profile; nothing caches across a profile change.

## 7. Acceptance criteria

Every criterion is a test or a script in CI. "Shapes" means the adversarial
set: `paragraphs`, `long-paragraph` (one paragraph of `N` lines),
`tight-list`, `nested-list`, `deep-nested-list`, `callout-blocks`,
`callout-table`, `table-rows`, `wide-table` (one row of `N` cells),
`fenced-code`, `list-fenced-code`, `directive-blocks`, `footnote-blocks`,
`definition-blocks`, `remote-reference`, `cjk-paragraphs`, and `batch` (16
scattered edits in one transaction). Every shape runs with edits at the start,
middle and end, and inside the deepest container.

### 7.1 Architecture compliance (all phases)

- A0.1 `tests/modules.rs` parses `use` items under `src/session/` and fails on
  any import against the direction in §1 (`driver` → `view`, `text` → any
  syntax module, `view` → `driver`).
- A0.2 The same test fails on `Cell`, `RefCell`, `Mutex`, `RwLock`, `OnceCell`
  or `static mut` under `src/session/`, and a compile-time assertion keeps
  `Snapshot: Send + Sync + 'static`.
- A0.3 Only `session::driver` can construct `DriverState` (`pub(crate)` fields,
  no public constructor); checked by `scripts/audit/check-public-surface.sh`.
- A0.4 UTF-16 arithmetic (`utf16` identifiers, surrogate constants) appears only
  in `session/text.rs`; any other file referencing them fails A0.1.
- A0.5 Computing `tile_tokens`, `tile_nodes` or any `TextView` call leaves every
  parse counter (`scanned_bytes`, `inline_bytes`, `block_lines`, …) at zero.
- A0.6 `tests/names.rs` passes for every new identifier.
- A0.7 `tests/freeze.rs`, the 4,199 shared fixtures, the 676 upstream examples and
  `conformance:*` targets produce byte-identical canonical AST and MCB4 AST
  output before and after each phase (the diff message changes only in phase 4).

### 7.2 R1 tokens

- A1.1 For every fixture, every upstream example and every step of the seeded
  edit fuzzer (20 × 100 in CI, 100 × 500 long run), tile ranges partition
  `[0, len)` and each tile's tokens partition the tile.
- A1.1a A whitespace-only document, leading blank lines and trailing blank
  lines produce `Space` tokens owned by `TokenOwner::Tile`, and `Node` ordinals
  are always valid indexes into `tile_nodes(...).nodes`.
- A1.2 For every node, its delimiter tokens lie inside its span and outside
  every child's span, and `span = delimiters ∪ children ∪ own Space/Prefix`.
- A1.3 Every `partner` is symmetric and both ends belong to the same node;
  for block delimiters, `partner_of` from either fence returns the other.
- A1.4 `tile_tokens` from an incremental snapshot equal those from a fresh
  `Session::open` on the same text, at every fuzz step.
- A1.5 Replacing the first tile of a 10,000-line quote or list reports at most
  that tile and its convergence neighbour, not the tiles holding later prefixes.

### 7.3 R2 diff

- A2.1 Completeness and tightness (§4.1) hold at every fuzz step against a
  fresh parse, comparing `tile_nodes` and `tile_tokens` tile by tile.
- A2.2 A single-character edit whose effect is local (it adds, removes or
  changes no definition, and opens or closes no multi-line construct) lists at
  most 2 tiles in every shape, plus `Container` tiles only when a container
  property actually changed. Edits with non-local effects are bounded by A4
  instead: their tile count equals the tiles whose parse really changed.
- A2.2b For every fenced code and formula block in every fixture and fuzz
  step, concatenating the `LeafPiece::literal` of its tiles equals the
  canonical node's `literal`, and `tile_nodes` on an interior tile of a
  `fenced-code` / `list-fenced-code` block of `N` lines passes the sublinear
  gate.
- A2.2a For each tile reported with `Cause::Container`, `tile_nodes(...).path`
  alone reproduces the tile's rendering state from a fresh parse
  (`ContainerProps`, `anchor` and `attributes` equal), with no
  whole-document materialization; editing an opener's attributes reports every
  interior tile of that container with `Cause::Container`.
- A2.3 Queries whose output is bounded (`tile_index_of`, `tile_at_byte`,
  `container_bounds`, `partner_of`) pass `check-rust-sublinear.mjs`
  (≤ 1.5× instructions at `4N`) in every shape.
- A2.3a `tile_nodes` and `tile_tokens` are output-sensitive: in shapes where the
  tile size is fixed and `N` grows (paragraphs, lists, tables, fences, …) they
  pass the sublinear gate; in `long-paragraph` and `wide-table`, where one tile
  grows with `N`, instructions per output byte stay within 1.5× at `4N` (the
  linear harness of `check-rust-linear.mjs`). A bounded-slice query over part of
  one huge tile depends on risk 1 and is not promised before it.

### 7.4 R3 half-typed input

- A3.1 Keystroke scripts type, one character per transaction, each of:
  `*x*`, `**x**`, `_x_`, `__x__`, `~~x~~`, `~x~`, `^x^`, `==x==`, `++x++`,
  `` `x` ``, ``` ``x`` ```, `[x](u "t")`, `![x](u)`, `[x][r]`, `[^n]`, `^[n]`,
  `[[x]]`, `$x$`, `$$x$$`, `<https://x>`, `%%x%%`, `<!--x-->`, `[x]{.c}`, and
  the block openers ```` ``` ````, `~~~`, `$$`, `:::`, `> [!note]`, `---`
  frontmatter. Each runs at random positions in every shape.
- A3.2 At every prefix of an inline script: incremental equals fresh parse;
  every typed marker byte is `Delimiter` with a state from §3.1 or `Literal`
  by the §3.1 rule, never `Content`; `EditDiff::tiles` holds only the host's
  tile (plus `Reference` tiles when the script itself adds a definition).
- A3.2a Rejection at the last byte is `Literal`, not `Unclosed`: `[x](u "t"x`,
  ``a `` `x` `` at host end, `**a**` followed by a closer-only run, and each
  construct's equivalent are in the scripts.
- A3.3 A table of expected states per prefix (`specs/editor/mark-states.json`)
  covers each script once, so the states are reviewed, not just consistent.
- A3.4 Per-keystroke instructions pass the sublinear gate in every shape,
  including `long-paragraph` and `wide-table` (see §9, risk 1).

### 7.5 R4 non-local

- A4.1 Existing `E03`, `E06`, `E04` fixtures plus: definition added, removed,
  shadowed and relabelled (case folding, inner whitespace) inside every
  container family; footnote definitions; a definition inside a fence that
  then closes.
- A4.2 Opening a fence, HTML block, formula block, directive, comment block or
  frontmatter reports exactly the tiles whose parse changed (checked against a
  fresh parse) and does work proportional to them; closing it again restores
  the original tiles' content.
- A4.3 `counters.fallback_reasons` is empty for every fuzz step that does not
  switch profile.
- A4.4 Adding a definition with `k` dependents costs `O(k · host + log B)`: the
  instruction count with 10 dependents in a document of `N` and of `4N`
  stays within 1.5×.

### 7.6 R5 punctuation-adjacent delimiters

- A5.1 With `LooseFlanks` on, `specs/fixtures/punctuation.txt` gains the table in
  §6.1 plus each delimiter family (`*`, `_`, `~~`, `~`, `^`, `==`, `++`) against
  ASCII, Unicode and CJK punctuation on each side, and all pass.
- A5.2 With it on, exactly CommonMark examples 352, 354, 368, 369, 380 and 392
  differ, and they are named in `docs/specs/dialect/emphasis.md`
  (`tests/upstream.rs` enforces both directions).
- A5.3 With it off (`DialectProfile::commonmark()`), every CommonMark, GFM and
  upstream example is unchanged.
- A5.4 The test cases of the CJK-friendly specification pass with it on, except
  cases that rely on the `_` word rule; those are listed by number.
- A5.5 Every project fixture whose result changes is updated in the same PR with
  a one-line reason per example.

### 7.7 R6 snapshots

- A6.1 A stress test runs 8 reader threads materializing tokens and nodes from
  held snapshots while the writer commits 10,000 edits; every reader's result
  equals a fresh parse of that snapshot's text.
- A6.2 After an edit in the middle of a 4 MiB document, more than 99% of text
  leaves and block records are pointer-shared with the previous snapshot.
- A6.3 Commit, `to_unit`, `to_byte`, `line_at` pass the sublinear gate from
  64 KiB up to 64 MiB documents.

### 7.7a Dialect configuration

- A8.1 `Base::CommonMark` passes all 652 CommonMark spec examples with no named
  differences, and `Base::Core` passes them with exactly the differences named
  in `docs/specs/dialect/*.md` (`tests/upstream.rs` run once per base).
- A8.2 For each `Feature`, `Core` minus that feature produces no node kind,
  token or event that the feature owns on every fixture, and its fixtures
  parse as plain CommonMark plus the remaining features (a per-feature fixture
  section states the expected output).
- A8.3 Every combination rejected by `ProfileBuilder::build` is rejected with
  the same `ProfileError` and feature codes through the C ABI and in each
  binding; a generated table test enumerates all single toggles and every
  declared `requires` pair.
- A8.4 The feature lists in Rust, Swift, Kotlin and ES are generated from one
  source, and `scripts/audit/check-public-surface.sh` fails if a binding's list
  differs.
- A8.5 The fuzz and locality gates (A1–A4) run under both bases.

### 7.8 R7 units

- A7.1 Property tests: `to_byte(to_unit(b)) == b` at every char boundary, and
  `to_unit` rejects offsets inside a scalar or surrogate pair, on text with
  astral characters, combining marks, CRLF, lone CR and empty lines.
- A7.2 For a UTF-16 session, every offset in the encoded diff and token
  messages equals the UTF-16 offset an independent `encode_utf16` count
  gives, in old and new coordinates.
- A7.3 A0.4 holds.

## 8. Phases

Each phase ends with its criteria green, plus A0.*, and is one PR.

| Phase | Work | Exit criteria |
| --- | --- | --- |
| 1 | Height-generic `TextStore`, `TextView`, public conversions | A6.2, A6.3, A7.1, A0.* |
| 2 | Event classification, `MarkState` events in L2, AST joining | A1.1–A1.4, A3.2–A3.3, A0.7 |
| 3 | `tile_index_of`, `tile_tokens`, `tile_nodes` with `ContainerProps` and `LeafPiece`, `container_bounds` | A1.1a, A1.5, A2.2b, A2.3, A2.3a, A0.5 |
| 4 | Unified `EditDiff`, MCB4 diff message v2, remove `RootEnvelope` fallback | A2.1, A2.2, A2.2a, A4.*, A7.2 |
| 5 | `Feature::LooseFlanks` | A5.* |
| 6 | `ProfileChoice`, feature codes, C ABI and MCB4 profile errors | A8.1–A8.3, A8.5 |
| 7 | Bindings (Swift, Kotlin, ES) expose profiles, tokens, tile nodes, unified diff, unit-converted offsets | Platform `conformance:*` targets; A6.1 and A8.4 per platform |

Phase 2 also adds the `long-paragraph` and `wide-table` shapes to
`examples/sublinear.rs`; they are expected to fail A3.4 until risk 1 is
resolved.

## 9. Risks and open items

1. **Inline locality inside one host.** A host is reparsed in full
   (`incremental-engine.md` §2.1, `InlineLevel`). A keystroke in a 100 KB
   paragraph or a very wide table row costs the whole host. Meeting A3.4 needs
   inline checkpoints: delimiter- and bracket-stack summaries at line starts
   inside a host with convergence, the same model as block checkpoints. This
   is a separate design; until it lands A3.4 is red for those two shapes and
   the report says so.
2. **Token gaps.** If A1.1 finds bytes no leaf event covers, the owning
   construct is fixed; the number of constructs affected is unknown until the
   test runs.
3. **Wire change.** Phase 4 changes the diff message and breaks every binding
   that decodes it, in one coordinated change.

## 10. Decisions for review

- **D1.** Which punctuation rule `DialectProfile::core()` uses by default:
  Loose, East Asian only, or strict. Recommended: Loose. It is the only option
  that fixes the Latin LLM cases as well as CJK, it costs six CommonMark
  examples (one real nesting change, five literal-to-emphasis), and the
  CommonMark profile stays strict for anyone who needs spec output.
- **D2.** Replace the four owner lists with `EditDiff::tiles` and bump the
  MCB4 diff message, rather than add a fifth list. Recommended: replace,
  because the lists overlap and AGENTS.md asks to remove superseded paths.
- **D3.** Land the Rust surface (phases 1–6) before bindings (phase 7).
  Recommended: yes, so the model settles before three platforms copy it.
