# Editor Integration Architecture

Status: implemented in the Rust core and in the Swift, Kotlin and ES bindings.
It extends [the incremental engine](incremental-engine.md) and does not change the
[canonical AST contract](../specs/canonical-ast.md) or the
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
- Exposing the new reader, snapshot and profile surfaces through Swift, Kotlin
  and ES in the earlier phases. New public capabilities settle in Rust first
  (§8, phase 7 covers bindings); phases 4 and 5 touch bindings only to keep
  existing diff decoders and shared fixture conformance green.
- Rendering or layout. The core reports what changed; the projection layer
  decides how to redraw.

## 1. Layers and ownership

One piece of state has one writer. Readers never mutate, cache through
interior mutability, or call back into a writer.

| Layer | Module | Owns (sole writer) | Reads | Never |
| --- | --- | --- | --- | --- |
| L0 Text | `session::text` (`TextStore`, `PositionMap`) | Bytes, line breaks, per-node `(bytes, utf16, breaks)` summaries, every unit conversion | — | Knows about syntax |
| L1 Block | `session::tree` (`TileTree`, `TileRecord`) | Tiles, checkpoints, container frames, tile-relative **block events** | L0 | Resolves inline syntax |
| L2 Inline | `session::tree::InlineData` produced by the inline runner | Per-host resolved **inline events**, including delimiter state (§3) | L0, L3 (probe only) | Spans hosts |
| L3 Relation | `session::index` (`RelationIndex`) | Definition candidates and winners, host dependents, `OwnerId → OrderKey` | L1, L2 summaries | Parses |
| L4 Transaction | `session::driver` | The only code that builds a `DriverState`; produces `Snapshot` and `EditDiff` | L0–L3 | Is reachable from a reader |
| L5 Readers (new) | `session::read`, `session::drive` | Nothing persistent. Pure functions `Snapshot → SourceText / tokens / tile nodes` | L0–L3 of one snapshot | Mutates, allocates shared caches, calls the driver, counts parse work |
| L6 Edge | `wire`, `ffi`, bindings | Encoding only; converts outbound offsets to the session unit by calling L0 through `SourceText` | L5 | Does its own UTF-16 arithmetic |

The canonical AST (`ast::Node`) stays a projection of L1 + L2 + L3. The new
token reading (§2) is a second projection of the same events. Neither is a
source of truth, and neither is stored.

Dependency direction is strictly downward in the table: `read` may import
`text`, `tree`, `index`; `driver` may not import `read`; `text` imports none of
them. §7.1 turns this into a test.

## 2. R1: Lossless tokens and delimiter ranges

### 2.1 Model

Every byte of a snapshot belongs to exactly one **token**. Tokens are the leaf
events that the block and inline layers already store; the reader only
classifies them.

```rust
pub struct Token {
    pub bounds: Bounds,          // absolute UTF-8 bytes
    pub class: Class,
    pub owner: TokenOwner,
}

pub enum Class {
    Content,                     // text the node presents
    Delimiter(Mark),             // syntax the node hides or styles
    Prefix,                      // container continuation: `>`, list marker, container indentation
    Space,                       // insignificant whitespace, line endings, blank lines
    Literal,                     // marker-like bytes the grammar rejected (§3)
}

pub struct Mark {
    pub role: MarkRole,          // Open, Close, or Inner (e.g. `](` of a link)
    pub state: MarkState,        // §3
    pub partner: Option<Partner>,
}

pub enum MarkRole {
    Open,
    Close,
    Inner,
}

pub enum Partner {
    Local(u32),                  // index of the matching delimiter among the tokens that were read
    Apart,                       // the matching delimiter is in this tile, outside the part that was read
    Container(u16),              // opposite fence of the container at this depth, in another tile
}

pub enum TokenOwner {
    Node(u32),                   // pre-order ordinal in the forest `TileNodes::nodes` (§4)
    Container(u16),              // depth in `TileNodes::path`: prefixes, fences, or attached `#id#`
    Tile,                        // bytes outside every node and container: inter-block blank lines,
                                 // leading or trailing whitespace, a whitespace-only document
}
```

(`Mark` and `MarkRole` avoid colliding with `ast::Delimiter` and
`session::Side`, and obey `tests/names.rs`.)

`TokenOwner::Tile` exists because full coverage must not depend on the
canonical AST: the document span ends at its last content (§2.3), and a
whitespace-only document has no content node at all. Those bytes are `Space`
tokens owned by their tile, never by a fabricated node.

`TokenOwner::Container(depth)` is deliberate. A quote prefix on line 500
belongs to a container that opened in an earlier tile; naming that container
by depth, not by the opening tile's `OwnerId`, means replacing the opening
tile does not invalidate the prefix tokens of every later tile. A standalone
`#id#` block-identifier tile (`TileNode::AnchorLine`) that attaches to a
preceding `List`, `Callout` or `Table` likewise carries that container at the
innermost depth of `TileNodes::path` (§4.2) and owns its `#id#` delimiter
tokens through `TokenOwner::Container(depth)`. This keeps R1 compatible with
locality.

`partner` gives linked deletion: deleting one `**` lets the editor find and
delete the other without reparsing. A pair whose two delimiters are in one
piece of a tile (§4.3) names the other by its place in the read (`Local`). A
read can hold one delimiter of a pair and not the other, a read of a part of
a tile (`tile_tokens_in`) and a read of one piece alike: that one is `Apart`,
its `MarkRole` tells on which side the other is, and
`Snapshot::partner_of(tile, token)` resolves it in `O(d log B + piece)` for a
pair under `d` open inline nodes, from the inline `Balance` of the pieces
(§4.3): no piece between the two is read. Raw text of a paragraph (a code
span, an inline formula, an inline comment) that is in more than one piece
pairs the same way, from a `Balance` of its own (`TileStats::shared`): raw
text is in no other, so the piece that opens it is the last one before that
leaves raw text open, and the one that closes it the first after that closes
some. Split block fences (fenced code, `$$` / `\[` formula blocks,
`:::` directives) open and close in different tiles, so the opener and closer
each name `Container(depth)`, and `Snapshot::partner_of(tile, token)` resolves
it in `O(log B + fence_tile)`: the container's bounds come from
`container_bounds(tile, depth)`, its opening tile from
`tile_at_byte(bounds.start)` and its closing fence tile from
`tile_at_byte(bounds.end - 1)` (stepping before a trailing attached `#id#`
tile when present), and the matching fence is the `Delimiter` token in that
tile whose owner is `TokenOwner::Container(depth)` with the opposite
`MarkRole` (`Open` ↔ `Close`). Matching by `(Container(depth), MarkRole)`
remains exact when the same line also carries task-list `[x]` or attribute
`{#id .cls}` delimiters.

### 2.2 Derivation

- Each event `Name` gets exactly one `Class` in an exhaustive `match`, the same
  pattern as `Name::role` (`src/event.rs:4034`). A new event name does not
  compile until it is classified.
- Tokens come from `TileRecord::block_events` and each host's
  `InlineData::sub_events`, shifted by the tile start. No byte is rescanned
  and no rule runs; the reader increments no parse counter.
- A gap between leaf events is a tokenizer defect. It is fixed in the
  construct that left the gap, not filled by the reader.

### 2.3 Interface (`Snapshot`, all `O(log B + tile)`)

```rust
impl Snapshot {
    pub fn tile_index_of(&self, owner: OwnerId) -> Option<usize>;              // O(log B)
    pub fn tile_at_byte(&self, offset: usize) -> Option<usize>;                // O(log B), offset <= len_bytes()
    pub fn tile_tokens(&self, tile: usize) -> Option<Vec<Token>>;              // tokens partition the tile
    pub fn tile_nodes(&self, tile: usize) -> Option<TileNodes>;                // §4
    pub fn tile_tokens_in(&self, tile: usize, bounds: Bounds) -> Option<Vec<Token>>;
    pub fn tile_nodes_in(&self, tile: usize, bounds: Bounds) -> Option<TileNodes>;
    pub fn partner_of(&self, tile: usize, token: u32) -> Option<(usize, u32)>; // (tile, token_index)
}
```

`tile_tokens` and `tile_nodes` return `None` when `tile >= self.tile_count()`.

A tile is a whole line, however long. `tile_nodes_in` and `tile_tokens_in` are
the one read: they read the least part of the tile that is read alone and
holds `bounds` (absolute, inside the tile; `None` otherwise), in
`O(log B + part)`, and `tile_nodes` and `tile_tokens` are that read for the
bounds of the tile. `TileNodes::bounds` tells which part was read. The parts
of a tile follow each other and cover it; the tokens of a part are those of
the tile inside it, and a `Partner::Local` index counts among the tokens that
were read. The `path` of a part holds the containers of the tile and, after
them, each node of the tile that the part is inside (the `TableRow` of a wide
row, with the column its first cell is of); the path of the whole tile holds
no such node. Where a part ends is not public: a host reads what it shows and
keeps `TileNodes::bounds`.
On a non-empty document, `tile_at_byte` returns the tile containing `offset`
for `offset < self.len_bytes()`, the last tile (`self.tile_count() - 1`) for
`offset == self.len_bytes()` (cursor at end of document), and `None` for
`offset > self.len_bytes()`; an empty document has no tiles and returns `None`.
The canonical AST is unchanged, including its documented choice that the
document range ends at its last content. Full coverage is a property of the
token reading: tile ranges partition `[0, len)`, and each tile's tokens partition
the tile.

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
`label_end.rs`), and no further input can repair it. Failed construct probes
therefore record:

```rust
pub enum Miss {
    Exhausted,                 // input ended while the construct could still complete
    Refused { at: usize },     // this byte made completion impossible
}
```

The parser's two construct mechanisms record `MarkState` from that single rule:

- **Rollback attempts and negative-scan caches (`Tokenizer::attempt`,
  `Tokenizer::scan`).** Constructs that abort with `State::Nok` (`raw_text`,
  `formula`, `autolink`, `html_text`, `comment`, `cross_link`,
  `directive_text`, `citation`, `attributes`, and inline resource suffixes in
  `label_end`) report `Miss` to `Tokenizer` before rolling back `events`.
  Negative-lookahead memoization (`Tokenizer::scan` barren slots) stores the
  `Miss` variant beside the cached failure so a second opener in the same host
  preserves `Exhausted` versus `Refused` in `O(1)` without rescanning. On
  rollback, `Exhausted` emits an `Unclosed` marker event for the opener;
  `Refused` leaves its bytes as `Literal`.
- **Post-scan pairing (`attention::resolve`, `label_end::resolve`).**
  Constructs that tokenize candidate runs or brackets and pair them during
  resolution mark matched pairs `Paired`, balanced reference brackets lacking a
  winning definition in L3 `Unresolved`, remaining opener-capable candidates
  with no rejecting context `Unclosed`, unpaired flanking runs left over in a
  rejected context (`b** c`) `Unmatched`, and non-flanking runs (`a ** b`)
  `Literal`.

(The names avoid letters `tests/names.rs` forbids.) A construct that cannot
distinguish `Exhausted` from `Refused` is a defect in that construct, caught by
A3.3.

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
the specified parse of each prefix. The core does not hide it. The token reading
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
    pub before: Option<Bounds>,            // None: inserted
    pub after: Option<Bounds>,             // None: removed
    pub touched: Option<Bounds>,           // the part of `after` to read again
    pub causes: Causes,                    // bit set
}

pub enum Cause { Text, Structure, Reference, Container }
```

- `Text`: source bytes inside the tile changed.
- `Structure`: the tile's own contribution (`nodes`, `piece`, `opener` or
  `tile_tokens`) changed after shifting untouched coordinates by `text_edits`
  (implies a relayout; includes literal edits inside a `Text` or `LeafPiece`).
- `Reference`: the definition that a link or an image of the tile names,
  before or now, is another: a node that holds `Destination::Reference` of
  its label. Its presence changed (`None <-> Some`, which also sets
  `Structure`) or its winning target value did (`Some(a) -> Some(b)`, where
  `nodes` and `tile_tokens` stay identical, so `Reference` appears without
  `Structure`). A label that a host asked for and made no such node of
  (`[^n](url)`, the `a` of `[a][b]`) has the host read again and lists
  nothing: the test oracle names the tiles by their nodes, with no
  exemption.
- `Container`: an inherited `NodeHead` field in `tile_nodes(...).path`
  changed (a field of `shell` but its `span`, `slot`, `offset` or `closed`—including list `tight`,
  table `columns`, fence `closed`, opener attributes, or a standalone `#id#`
  block identifier attaching to or detaching from an enclosing `List`,
  `Callout` or `Table`), without the tile's own bytes changing.

A change of a field of a container lists each tile of the container, so
that diff is as long as the container. The tiles that are as they were,
between two that are, are walked once beside those of the other side and
listed with no read of what is around them (`Finder::sweep`): the gate holds
such an edit to the limit of each other, but for a fixed cost of each tile
that it lists more at the larger size (`PER_TILE`). Where an edit parts a
container in two, the tiles of the part whose fields are as they were are
each looked at with what is around them still.

`touched` is inside `after` and is read alone (`tile_nodes_in(tile, touched)`
returns exactly it). Each part of the tile before it and after it reads as it
did, shifted: its bytes, its tokens, its path and its nodes, so a host that
keeps what it read of each part reads none of them again, and an edit in a
line of any length costs the host the part and not the line. A part copies
fields of nodes around it (the kind of a block cut in parts, the column of
the first cell of a part of a row, the fields of a citation), so where one of
those is another, `touched` holds each part that shows it
([language server](language-server.md) §6.1). It is the whole of `after` for a tile that
came, and wherever a change is not of one place in the tile (a `Container`
field, another shape of the path, the block the line is of).

A tile not listed is unchanged except for a shift given by `text_edits`. The
diff is **complete** (every tile for which any of the four predicates above
holds is listed with all matching cause bits) and **tight** (no listed tile
carries a cause bit whose predicate did not occur, and untouched shifted tiles
are omitted). Both are checked against a fresh parse (A2).

This replaces `removed_owners`, `inserted_owners`, `replaced_owners` and
`semantic_owners`; the old lists are removed, not kept beside it. The MCB4
diff message changes accordingly (decision D2).

### 4.2 Per-tile nodes

```rust
pub struct TileNodes {
    pub bounds: Bounds,
    pub path: Vec<NodeHead>,               // the nodes that reach past the read, outermost first
    pub nodes: Vec<Node>,                  // complete nodes this tile contributes, absolute spans
    pub piece: Option<LeafPiece>,          // this tile's share of a leaf split across tiles
}

pub struct LeafPiece {
    pub bounds: Bounds,                    // the tile's lines of the leaf, absolute
    pub literal: String,                   // those lines after container prefixes and fence indentation
}

pub struct NodeHead {
    pub shell: Node,                       // the node with none of the nodes it holds, span `0..0`
    pub slot: u32,                         // which list of `shell` takes what the read has of it
    pub offset: Option<u32>,               // nodes of that list before the read, where counted
    pub closed: bool,                      // the fence that closes it is there, where a fence does
    pub opener: Option<ContainerOpener>,   // present when this read opens it
}

pub struct ContainerOpener {
    pub bounds: Bounds,
    pub head_nodes: u32,                   // leading roots at this depth in `nodes` that belong to
                                           // `Callout::title`, `DirectiveBlock::label`,
                                           // `Definition::term`, or `Table::head` rather than `content`
}

impl Snapshot {
    pub fn container_bounds(&self, tile: usize, depth: u16) -> Option<Bounds>; // O(log B)
}
```

There is one form for what holds a read and one law for what goes where. A
node whose span is inside the bounds that were read is a complete node of
`nodes`; a node that meets them and reaches past them is a `NodeHead` of
`path`; a literal that they cut is the `piece`. A whole tile and a part of one
(§2.3) are read by that law, so a row of a table is a node of its tile and a
head of a part of it, and the same holds for any node of a line.

`shell.span` is `0..0` in each head: a head tells neither where its node
starts nor where it ends, so no head of an inner tile changes when its
container grows or moves, and the whole is `container_bounds`. `slot` is `0` for the title of a callout, the head
of a table, the label of a directive and the term of a definition, `1` for the
content after them, `1 + k` for the `k`-th `: ` of a definition, and `0` in a
node that holds one list. `offset` is told where the node counts it in bounded
time: the column of the first cell that a part of a row holds, with the
`columns` of the `Table` head around it cut to the columns of those cells, so
cell `i` of `nodes` is in column `i` of `columns`. No other node counts it:
the place of an item in its list would change in each tile after an item
that is typed, which is the cost that a head with no span is there to avoid.
`closed` tells whether the fence of a fenced code block, a formula block or a
directive is there, and is `true` for a node that no fence closes.

Each leaf whose lines are kept as written is a leaf in the canonical AST and
one tile a line in the block tree: fenced code, a formula block (`$$` / `\[`
and ```` ```formula ````), a block comment (`%%`), frontmatter, indented code
and an HTML block. One state says which leaf is open across a cut
(`FlowState::Raw(RawLeaf)`), one construct reads a line of any of them
(`construct::raw_lines`), and one item holds the lines of a tile
(`TileNode::Leaf` with `LeafLines::Raw`). In the tile reading the leaf is the
innermost `NodeHead` (a `CodeBlock`, `FormulaBlock`, `Comment`, `Metadata` or
`HtmlBlock` shell) plus a `LeafPiece` holding only that tile's untrimmed
lines, so an interior tile is redrawn in `O(log B + tile)` without
materializing the whole block. Concatenating `LeafPiece::literal` in order
equals the canonical literal of the leaf (after trimming outer block
whitespace for a `FormulaBlock`). A leaf of one tile is a complete `Node` in
`nodes`. What closes a block comment and frontmatter is a line far from the
line that opens them: whether such a line is there is asked of the text,
which keeps of each stretch of a line what it is to those lines
(`util::line::LineScan` in `TextStats`), so the opening line is read with no
scan to the closer. In no container the text tells where the first such
line is, with no line between read. In containers (`raw_lines::closes_at`)
the tiles of the parse before tell how far the lines go on in those
containers (`TileStats::firm`, summed up of `TileRecord::held_depth`, which
`TileTree::firm_ahead` walks in `O(log B)`), and the text tells which of
those lines end as a fence does (`Line::TailFence` in `LineScan`): only
those are read, so an edit that opens such a leaf reads no line of the
containers that it did not touch. A line that no tile tells of yet, as the
lines of the edit itself and each line of a first parse, is read as far as
its containers go, and what is after them is summed up, so no line is read
for its length. The answer is kept with the tile (`Ask::Closes`): an edit after the tile asks
again of the lines that it wrote alone (`LineSort`), and the tile is read
again where one of them closes the leaf, is in no such container, or is
the line that told. A tile that is read again for another reason is told
the answers it had that the text tells still (`ParseState::known`), so the
lines between are read once, when the opening line is first read.

A paragraph, and a setext heading, of more than one line is split the same
way: one tile per line, or per group of lines that an inline construct could
span (`incremental-engine.md` §3.2.1 and §3.3). So is each other leaf that
holds text when its line is cut in pieces (§4.3): an ATX heading, the title
of a callout, and a cell of a row, each with `LeafLines::Text`. In the tile reading it is the
innermost `NodeHead` (a `Paragraph` shell, or a `Heading` with its `level`), whose
`anchor` and `attributes` are those of the whole node, and `nodes` holds the
inline nodes of the tile's lines, each line ending included as the `SoftBreak`
or `LineBreak` that it is. Putting the `nodes` of its tiles side to side gives
the canonical node's content. A paragraph of one tile stays a complete `Node`
in `nodes`.

When a tile opens a container (`opener.is_some()`), any inline or row subtrees
owned by the opener's named header slot (`Callout::title`,
`DirectiveBlock::label`, `Definition::term`, `Table::head`) appear first in
`TileNodes::nodes` in canonical walk order, counted by
`ContainerOpener::head_nodes`, before `content` nodes; interior tiles have
`opener: None` and never clone opener subtrees. The `slot` of a `Definition`
head names which peer `: body` inside `Definition::bodies` the tile contributes
to (`1 + k`), nested inside a `DefinitionList` head. When a standalone `#id#` tile
(`TileNode::AnchorLine`) attaches to a preceding `List`, `Callout` or `Table`,
that container appears as the innermost `NodeHead` in the `#id#` tile's
`path` with `nodes` empty, matching its canonical `span`.

The `shell` of a head is the canonical node itself with each list of nodes and
each literal it holds left empty, so it carries the non-child fields of that
node (for example a fence's
`.numberLines startFrom="10"` or a directive's `.box role="note"`), so a tile
reported with `Cause::Container` (list `tight` flipped, table columns
realigned, fence closed, opener attributes edited, or a trailing `#id#`
attached or detached) can be redrawn from `tile_nodes` alone. A tile's own
`nodes`, `piece` and `opener` come from `TileRecord::rel_items` and its
hosts; inherited `NodeHead` fields and `container_bounds` come from
`TileTree` opener/tail lookups and the one associative summary of the peers
of a scope at any depth (`TileStats` and `ScopeStats` in `session/scope.rs`,
fused by the single rule `peer_fuses`) in `O(log B)`. The projection layer
redraws exactly the tiles in `EditDiff::tiles`.

One walk makes nodes of items: `ScopeDriver` (`session/drive.rs`) goes over
the items of a stretch of tiles once, with no recursion, and hands each
container to a `ScopeSink` as its head and the nodes right in it. The peers
that fuse are a run, and what a run is as a whole is the sum of its parts:
the driver sums up the parts that pass by, and for a run that goes on before
or after the stretch the tiles have the sum. `tile_nodes` is that walk over
one tile with a sink that lists the heads as `path`; `materialize_ast` is the
same walk over all tiles with a sink that makes each container's node from
its head, so the document is what the tiles say it is.

`path` is a chain because a tile holds one chain of containers: it opens
containers, each in the one before; has peers in the innermost one, which are
complete blocks, or the rows of one table, or one part of a list, a
definition list or a fenced block; and closes containers. The cutter ends a
tile before the first item that would leave that chain
(`session::tree::chain_break`), at the line that item starts on. A definition
is its term with its first body, and each further body is a peer of it
(`PeerDefBody`), so a tile holds one body. Lines of a leaf that goes on
in another tile are one item (`TileNode::Leaf`) and are alone in their
scope of the tile; after the last lines of a heading or of the title of a
callout, which are leaves of one line, the blocks that follow are peers. Where a cut leaves content open, with no blank line after
it, the next tile starts in `FlowState::Paragraph`: its first line is read
as a line of that content, or as what interrupts it.

`OwnerId → OrderKey` lives in L3 as a persistent map updated only for created
and removed owners, so `tile_index_of` is `O(log B)`.

### 4.3 Pieces of a line

A tile is the unit that the diff lists and an owner names. What is read at
once is a **piece**: a tile is the pieces of its lines, and a line of any
length is cut in pieces of a bound size, so an edit in it reads the pieces
around it and not the line. There is one model for each construct that a
line can be:

| What the line is | Where it is cut | State across the cut |
| --- | --- | --- |
| Text of a paragraph, of a setext heading | At a delimiter of its text (`prose_cut`) | `FlowState::Paragraph`, `LinePos::MidLine` |
| Text of an ATX heading, of the title of a callout | The same | `FlowState::Line(LineLeaf)` |
| A row of a table | After the pipe that closes a cell (`row_cut`), and in the text of a cell as text is | `FlowState::TableRow { cells, text, .. }` |
| A line of a leaf kept as written | At any character | `FlowState::Raw(RawLeaf)` |

- **Size.** A piece of text has more than `PROSE_SPAN` (512) bytes and no
  more than four times as much. No cut is at a fixed length: a cut is at a
  delimiter, and where no delimiter of a sort is near, the next sort is
  used (`Fine`):
  1. the end of a sentence, and then the start of a word (after a space),
     but of a word of 64 ASCII letters and digits or more, which is cut
     in itself: the piece that such a word starts in asks what the word
     is of;
  2. where no word starts for `PROSE_SPAN` bytes: a place between
     characters that are no markers. That is after a comma, a semicolon
     or one equals sign (two are a marker) that a letter, a digit, a
     quote or a character that is not ASCII follows, but a `w`, where a
     `www.` address is told by the character before it; after a space or
     a tab that a character that is not ASCII follows; between two
     characters that are not ASCII; and in a run of ASCII letters and
     digits with `WORD_SPAN` (32) of them on each side, so that no short
     token (a number, a size, a name before `@`) is cut;
  3. in a line of a leaf kept as written: each place between two
     characters.

  So a line with no space in it (minified JSON, CSV, Base64, a URL, text of
  a script that writes no spaces) is cut as any other, in a paragraph, in a
  cell and in a fence. Among the delimiters of a sort the best is told by a
  hash of the bytes around it, so the cuts are told by the bytes near them.
- **Hysteresis.** Where a line tells no best place (the same words over and
  over) it is cut where it was cut before, when that place is after the one
  that its bytes tell (`kept`). So where a line is cut is a function of its
  bytes and of its cuts before, within a bound: a cut is never more than
  `4 * PROSE_SPAN` after the cut before it, and never less than
  `PROSE_SPAN`. What is read is not history-dependent: whether a line is cut
  or whole, and at which place, changes no node and no token (A2.1 compares
  each against a fresh parse, whose cuts can be others); only which pieces
  an edit reads again can differ, within that bound.
- **What a cut in a word needs.** A literal link or an address that a cut is
  in is one of the text of both pieces: the piece before tells that its text
  reads on (`MORE`), and the piece after that a name or a protocol leads it
  (`led`): the cut is asked of the text after it (`ask`), and the two are
  read as one text where the address forms across the cut. An address in a link whose
  brackets are in other pieces is told so (`Brackets::linked`).
- **Atoms.** A line is cut in no attributes that could end it
  (`attributes::line_open`), and in no construct that the piece alone would
  read otherwise than the line does.
- **What a piece knows of the others.** Constructs of the text that pieces
  share are of three sorts, each with an associative summary in `TileStats`:
  nodes that a run of one piece opens and a run of another closes
  (`spans`, `paired`); raw text that goes on from a piece to the next
  (`shared`); and what the text itself tells far from a place (`RowScan`,
  `LineScan`, `CiteScan` in `TextStats`). A piece is read with what those
  tell of the pieces around it, and reads the same whether it is read alone
  or with them.
- **One node from its pieces.** `ScopeDriver` fuses the leaves of a scope
  into one node by the one rule (`peer_fuses`). A read of a tile, of a part
  of one, and the walk that tells the containers around a tile go over the
  same items; the last passes the pieces between the first and the last of a
  line by their summary (`ScopeDriver::pass`). What is after the last
  piece of a leaf of one line is where it is after the leaf whole: a tile
  ends with that piece as it does with a complete block (`chain_break`),
  and a lax line after the title of a header is the first content of its
  callout, whether the title is cut or not: the frame of its container tells
  at a border that the header ended there (`ContainerFrame::headed`).
- **Tokens.** Text that a piece ends in and the next goes on with is one
  token, in a paragraph and in raw text alike, so the tokens of a tile are
  the same however it is cut (A2.1 compares them against a fresh parse, whose
  cuts can be others).

## 5. R4: Non-local dependencies

The existing mechanism stays: definitions and their dependent hosts in L3;
open containers, tables and each leaf kept as written carried in
`CheckpointState` across tiles until replay converges (`FlowState::Raw`),
with what closes a block comment and frontmatter asked of the text
(`LineScan`, §4.2). This design adds three obligations:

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
  `DialectProfile::commonmark()` never enables it; `DialectProfile::core()`
  enables it by default (decision D1). Switching it in a live session is a
  profile switch (one whole-document pass, already supported).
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
    pub fn source_text(&self) -> SourceText<'_>;
}

pub struct SourceText<'a> { /* borrows the snapshot's TextStore */ }

impl SourceText<'_> {
    pub fn len(&self, unit: Unit) -> usize;                                           // O(1)
    pub fn line_count(&self) -> usize;                                                // O(1), >= 1
    pub fn chunks(&self, bounds: Bounds) -> Result<TextChunks<'_>, SessionError>;     // zero copy
    pub fn slice(&self, bounds: Bounds) -> Result<String, SessionError>;
    pub fn line_at(&self, byte: usize) -> Result<usize, SessionError>;                // O(log n), 0-based
    pub fn line_start(&self, line: usize) -> Result<usize, SessionError>;             // O(log n), 0-based
    pub fn to_unit(&self, byte: usize, unit: Unit) -> Result<usize, SessionError>;    // O(log n)
    pub fn to_byte(&self, offset: usize, unit: Unit) -> Result<usize, SessionError>;  // O(log n)
}
```

- `line_at` and `line_start` use 0-based line numbers (`0..line_count()`).
  Every fallible `SourceText` query (`chunks`, `slice`, `line_at`, `line_start`,
  `to_unit`, `to_byte`) returns `Result<_, SessionError>`
  (`SessionError::OutOfBounds` or `SessionError::NotCharBorder`) rather than
  panicking, clamping or mixing `Option` with `Result`; `Scope` and `Position`
  stay 1-based as the canonical AST contract specifies. `Snapshot::len_utf16`
  is removed in favour of `snapshot.source_text().len(Unit::Utf16)`.
- `TextStore` becomes a height-generic persistent B-tree: commit costs
  `O(k log n)` for `k` edits instead of rebuilding the root vector, and every
  lookup is `O(log n)` at any size.
- A `Snapshot` is `(Revision, Arc<DialectProfile>, Arc<DriverState>)`; clone is
  `O(1)`. Transaction-local `Cell<usize>` counters on `ParseState`
  (`src/parser.rs:27-29`, instantiated in `src/session/driver.rs`) become plain
  mutable fields on the tokenizer/driver state so the entire crate (`src/`)
  contains no interior mutability (`Cell`, `RefCell`, `OnceCell`, `Mutex`,
  `RwLock`, `OnceLock`) and no `static mut`.
- Dropping a snapshot frees only nodes no other revision shares, and is safe
  on any thread, so hosts can drop old revisions off the UI thread.
- Over the C ABI, `markdown_core_session_snapshot` clones an `Arc`-backed
  `*mut Snapshot` (`O(1)`), released on any thread by
  `markdown_core_snapshot_close`. Reader threads in Swift and Kotlin query
  `*const Snapshot` (`document`, `text`, `tile_tokens`, `tile_nodes`,
  `partner_of`, `container_bounds`) concurrently with writer commits on
  `*mut Session`, without locking `Session`.

### 6.3 R7: Units

- L0–L5 use UTF-8 bytes only. `Unit` appears in three places: edit input
  (`submit_edits_in_unit`), `SourceText` conversions, and L6 routing (`wire`,
  `ffi`).
- MCB4 carries document (`status = 0`), failure (`status = 1`), unified tile
  diff (`status = 2`), source text (`status = 3`), tile tokens (`status = 4`),
  and tile nodes (`status = 5`). The wire and FFI encoders convert every
  outbound offset of the tile layer (`EditDiff`, tokens, tile bounds, opener
  and share bounds, container bounds) to the session unit through
  `SourceText`. Old-coordinate offsets use the base snapshot's `SourceText`
  and new ones the new snapshot's `SourceText`; the transaction keeps
  both, so the encoder needs no extra state.
- The span of a node is the one offset that is in no unit but bytes, on
  every platform and in every message: `Markup.span` is a range of the UTF-8
  source in a document (`status = 0`) and in the nodes of a tile
  (`status = 5`) alike. A node of a tile is therefore the node the document
  has there, and what takes a node of a document (`scope`, `dump`, a
  comparison) takes a node of a tile with nothing converted. The conversion
  is one call at the edge for the editor that slices its own text:
  `markdown_core_snapshot_unit_at` (`Snapshot.unitAt`, `unit(at:)`) gives a
  byte of the snapshot's text in the session unit by `SourceText::to_unit`.
- Rust callers that want UTF-16 call `SourceText::to_unit` themselves; the Rust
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

- `Base::Core` is the full Markdown Core dialect, including `LooseFlanks`
  (decision D1). `Base::CommonMark` is strict CommonMark 0.31.2 with every
  optional feature off.
- Built-in feature dependencies are declared explicitly (`Feature::Spans`
  requires `Feature::Attributes`, replacing the silent guard in
  `construct/label_end.rs:266-267`). `ProfileError` gains
  `AbsentFeature { feature, absent }`, `ContradictedFeature(Feature)` (present
  in both `enable` and `disable`), `UnknownFeature(u16)` and `UnknownBase(u8)`
  alongside the custom-rule DAG variants (`DuplicateRule`, `AbsentRequired`,
  `OrderLoop`, `UnorderedConflict`), so an invalid choice fails with a typed
  error on every platform, never silently.
- `Feature` gets a stable numeric code (`u16`, never reused).
  `markdown_core_session_open_with_profile` takes
  `(source, size, unit, base, enable, enable_len, disable, disable_len,
  out_session: *mut *mut Session) -> *mut u8`, writing `*out_session` and
  returning null on success, or returning a caller-owned MCB4 `status = 1`
  failure message that carries the `ProfileError` variant and the feature codes
  it names.
- Swift, Kotlin and ES expose the same shape idiomatically
  (`Profile.core.enabling(.tables).disabling(.citations)` and equivalents),
  generated from one feature table so the three lists cannot drift.
- `Session::set_profile` (`markdown_core_session_set_profile` over FFI) is
  exposed the same way and returns the MCB4 diff or failure message directly.
  It is a whole-document pass (`FallbackReason::ProfileSwitch`), the one
  allowed fallback.
- Custom rules (`ProfileBuilder::register_rule`, `RuleSpec::custom_inline` is a
  Rust `fn` pointer) stay Rust-only; they cannot cross the C ABI safely.
- `ProfileId` is part of every snapshot, and the token reading, tile nodes and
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
  any import against the direction in §1 (`driver` → `read`, `text` → any
  syntax module, `read` → `driver`).
- A0.2 `tests/modules.rs` fails on any `core::cell` / `std::cell` (`Cell`,
  `RefCell`, `OnceCell`), `std::sync` (`Mutex`, `RwLock`, `OnceLock`) or
  `static mut` anywhere under `src/` (with `ParseState`'s `Cell` counters
  removed in phase 1), and a compile-time assertion keeps
  `Snapshot: Send + Sync + 'static`.
- A0.3 Only `session::driver` can construct `DriverState` (`pub(crate)` fields,
  no public constructor); checked by `scripts/audit/check-public-surface.sh`.
- A0.4 UTF-16 arithmetic and surrogate constants appear only in
  `session/text.rs` (`Unit::Utf16` routing in `session/mod.rs`, `wire.rs` and
  `ffi.rs` delegates to `SourceText` / `TextStore`, and `Snapshot::len_utf16` is
  removed); any other file performing UTF-16 arithmetic fails A0.1.
- A0.5 Computing `tile_tokens`, `tile_nodes` or any `SourceText` call leaves every
  parse counter (`scanned_bytes`, `inline_bytes`, `block_lines`, …) at zero.
- A0.6 `tests/names.rs` passes for every new identifier.
- A0.7 `tests/freeze.rs`, the 4,199 shared fixtures, the 676 upstream examples
  and `conformance:*` targets produce byte-identical canonical AST and MCB4 AST
  output before and after phases 1–4 and 6–7; phase 4 changes only the MCB4
  diff message, and phase 5 changes exclusively the 6 CommonMark examples and
  15 project fixtures reviewed under A5.2 and A5.5.

### 7.2 R1 tokens

- A1.1 For every fixture, every upstream example and every step of the seeded
  edit fuzzer (20 × 100 in CI, 100 × 500 long run), tile ranges partition
  `[0, len)` and each tile's tokens partition the tile.
- A1.1a A whitespace-only document, leading blank lines and trailing blank
  lines produce `Space` tokens owned by `TokenOwner::Tile`, attached standalone
  `#id#` tiles own their marker tokens through `TokenOwner::Container(depth)`,
  and `TokenOwner::Node(ord)` ordinals are always valid pre-order ordinals in
  the forest `tile_nodes(...).nodes`.
- A1.2 For every node `n` in `tile_nodes(...).nodes`, tokens owned by `n` lie
  inside `n.span` and outside every child's `span`, and `n.span` partitions
  into `n`'s own tokens (`Content`, `Delimiter`, `Literal`, `Space`, `Prefix`),
  its children's spans, and any enclosing-container continuation holes
  (`TokenOwner::Container(d)`) on lines inside `n.span`.
- A1.3 Every `partner` is symmetric: `Partner::Local` pairs share the same
  owner, and for split block fences `partner_of` from either fence returns the
  other `(tile, token_index)`.
- A1.4 `tile_tokens` from an incremental snapshot equal those from a fresh
  `Session::open` on the same text, at every fuzz step.
- A1.5 Replacing the first tile of a 10,000-line quote or list reports at most
  that tile and its convergence neighbour, not the tiles holding later prefixes.

### 7.3 R2 diff

- A2.1 Completeness and tightness (§4.1) hold at every fuzz step against a
  fresh parse, comparing `tile_nodes`, `tile_tokens` and resolved references
  tile by tile.
- A2.2 A single-character edit whose effect is local (it adds, removes or
  changes no definition, and opens or closes no multi-line construct) lists at
  most 2 tiles in every shape, plus `Container` tiles only when a container
  property actually changed. Edits with non-local effects are bounded by A4
  instead: their tile count equals the tiles whose parse really changed.
- A2.2a For each tile reported with `Cause::Container`, `tile_nodes(...).path`
  alone reproduces the tile's rendering state from a fresh parse
  (each head equal but for the `span` of its `shell`), with no
  whole-document materialization; editing an opener's attributes or attaching /
  detaching a trailing standalone `#id#` on a `List`, `Callout` or `Table`
  reports every affected tile of that container with `Cause::Container`.
- A2.2b For every fenced code block and fenced formula block (`$$` / `\[` and
  ```` ```formula ````) in every fixture and fuzz step, concatenating the
  `LeafPiece::literal` of its tiles equals `CodeBlock::literal` (or, after
  trimming outer block whitespace, `FormulaBlock::literal`), and `tile_nodes`
  on an interior tile of an `N`-line fenced code or fenced formula block passes
  the sublinear gate.
- A2.3 Queries whose output is bounded (`tile_index_of`, `tile_at_byte`,
  `container_bounds`, `partner_of`) pass `check-rust-sublinear.mjs`
  (≤ 1.5× instructions at `4N`) in every shape.
- A2.3a `tile_nodes` and `tile_tokens` are output-sensitive: in shapes where the
  tile size is fixed and `N` grows (paragraphs, lines of a long paragraph,
  lists, tables, fenced code, fenced formulas, HTML blocks, indented code,
  comment blocks, frontmatter, …) they pass the sublinear
  gate, `wide-table` among them (a row is cut at its cells). A tile that grows
  with `N` is one line of `N` bytes: it is read a part at a time
  (`tile_nodes_in`, `tile_tokens_in`), and a part passes the sublinear gate
  in each shape of one long line (`read:long-line`, `-pipes`, `-heading`,
  `-atx`, `-cell`, `-title`, `-emphasis`, `-runs`).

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
  tile (plus `Reference` tiles when the script itself adds a definition, and
  the lines of the host's paragraph that the tile takes in while a marker is
  a loose end, or lets go once it is closed: §9, risk 1).
- A3.2a Rejection at the last byte is `Literal`, not `Unclosed`: `[x](u "t"x`,
  ``a `` `x` `` at host end, `**a**` followed by a closer-only run, and each
  construct's equivalent are in the scripts.
- A3.3 A table of expected states per prefix (`specs/editor/mark-states.json`)
  covers each script once, so the states are reviewed, not just consistent.
- A3.4 Per-keystroke instructions pass the sublinear gate in every shape,
  including `long-paragraph`, `wide-table` and each shape of one long line
  (`long-line` and `long-line-{pipes,heading,atx,cell,title,emphasis,runs}`),
  which is edited at 16 places from its start to its end. One edit is exempt:
  `wide-table@start`, in the first tile of a head row, which counts the pipes
  of the head row and of the delimiter row (see §9, risk 1). The `flip:`
  form of a long line, a mark that turns what is after it into raw text, is
  gated as each other shape is: the pieces between the two marks are kept
  as they were read, and are told by the summaries that raw text holds them.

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

- A6.1 A stress test in Rust, Swift and Kotlin (via FFI `Snapshot` handles)
  runs 8 reader threads materializing tokens and nodes from held snapshots
  while the writer commits 10,000 edits; every reader's result equals a fresh
  parse of that snapshot's text. On ES (single-threaded WebAssembly memory per
  instance), held snapshots stay equal to fresh parses across 10,000
  interleaved writer edits and across worker instances.
- A6.2 After an edit in the middle of a 4 MiB document, more than 99% of text
  leaves and block records are pointer-shared with the previous snapshot.
- A6.3 Commit, `to_unit`, `to_byte`, `line_at` and `line_start` pass the
  sublinear gate from 64 KiB up to 64 MiB documents.

### 7.8 R7 units

- A7.1 Property tests: `to_byte(to_unit(b)) == b` at every char boundary, and
  `to_unit` rejects offsets inside a scalar or surrogate pair, on text with
  astral characters, combining marks, CRLF, lone CR and empty lines.
- A7.2 For a UTF-16 session, every offset in the encoded diff and token
  messages, and every bounds of the tile-node message, equals the UTF-16
  offset an independent `encode_utf16` count gives, in old and new
  coordinates. The span of each node of a tile-node message equals the span
  of that node in the document, in bytes, in each binding, and
  `markdown_core_snapshot_unit_at` of each end equals the independent count.
- A7.3 A0.4 holds.

### 7.9 Dialect configuration

- A8.1 `Base::CommonMark` passes all 652 CommonMark spec examples with no named
  differences, and `Base::Core` passes them with exactly the differences named
  in `docs/specs/dialect/*.md` (`tests/upstream.rs` run once per base).
- A8.2 For each `Feature`, `Core` minus that feature produces no node kind,
  token or event that the feature owns on every fixture, and its fixtures
  parse as plain CommonMark plus the remaining features. Each feature has a
  fixture file in `specs/profiles` that states each of its inputs four times:
  with the feature on and off in `Core`, and on and off over `CommonMark`
  (`specs/profiles/README.md`).
- A8.3 Every invalid `ProfileChoice` or FFI payload (`AbsentFeature`,
  `ContradictedFeature`, `UnknownFeature`, `UnknownBase`) is rejected with the
  same `ProfileError` variant and feature codes in Rust, through the C ABI and
  in each binding; a generated table test enumerates all single toggles,
  contradicted toggle pairs, and declared feature `requires` pairs (`Spans` →
  `Attributes`).
- A8.4 The feature lists in Rust, Swift, Kotlin and ES are generated from one
  source, and `scripts/audit/check-public-surface.sh` fails if a binding's list
  differs.
- A8.5 The fuzz and locality gates (A1–A4) run under both bases.

## 8. Phases

Each phase ends with its criteria green, plus A0.*, and is one PR.

| Phase | Work | Exit criteria |
| --- | --- | --- |
| 1 | Height-generic `TextStore`, `SourceText` (superseding `Snapshot::len_utf16`), public conversions, remove `Cell` from `ParseState` | A6.2, A6.3, A7.1, A7.3, A0.* |
| 2 | Event classification, `MarkState` events in L2 (`Miss` in `Tokenizer` + `resolve`), AST joining | Internal leaf-event partition & `MarkState` unit tests, A0.7 |
| 3 | `tile_index_of`, `tile_at_byte`, `tile_tokens`, `tile_nodes` (`NodeHead`, `ContainerOpener`, `LeafPiece`), `container_bounds`, `partner_of`, per-line `FormulaFlow` tiling | A1.1–A1.5, A2.2b, A2.3, A2.3a, A3.2a, A3.3, A6.1 (Rust), A0.5 |
| 4 | Unified `EditDiff`, MCB4 diff message (`status = 2`) with coordinated decoder updates in Swift, Kotlin and ES, remove `RootEnvelope` fallback | A2.1, A2.2, A2.2a, A3.1, A3.2, A3.4 (except risk-1 shapes), A4.*, A7.2 (diff), `conformance:*` |
| 5 | `Feature::LooseFlanks` enabled in `DialectProfile::core()`, fixture/spec updates, rebuild native binding parser artifacts | A5.*, `conformance:*` |
| 6 | `ProfileChoice`, feature requirements and codes, FFI `Snapshot` handle, C ABI and MCB4 profile/token/tile-node messages | A7.2 (tokens, tile nodes), A8.1–A8.3 (Rust, C ABI), A8.5 |
| 7 | Bindings (Swift, Kotlin, ES) expose `Snapshot` handles, profiles, tokens, tile nodes, unit-converted readers | Platform `conformance:*` targets; A6.1, A8.3 and A8.4 per platform |

Phase 2 also adds the `long-paragraph` and `wide-table` shapes to
`examples/sublinear.rs`, and the shapes of one long line (`long-line` and
`long-line-{pipes,heading,atx,cell,title,emphasis,runs}`); each is gated by
A3.4, but for `wide-table@start` (risk 1).

## 9. Risks and open items

1. **Inline locality inside one line.** A line of any length is read a
   piece at a time (§4.3), so a keystroke in a line of 100 KB costs the
   pieces around it: `long-line` and each shape like it pass A3.4. What
   remains are costs of what the text is, and not of its length alone:
   - A construct that the end of its piece stops (a half-typed link
     destination or title, an HTML tag, attributes, a formula) is asked of
     the text after it: the piece is read with the pieces after it on a
     view of the text, as much of them as the construct goes on, and no
     piece is changed where it does not form. Where it forms, and is no raw
     text, the pieces that it is in are read as one, from its first to its
     last: that extent is told by the text alone. The tile that reads
     them so holds each piece as it reads alone (`TileRecord::alone`):
     what ties the pieces is told by those, and by nothing that an earlier
     read left, and where they are read as one no more each is a tile
     again, with no line scanned anew. The tile ends where it is cut when
     read so, which can be past the pieces (a row of a table takes the
     blank line after it): the tiles after it are read from there, and
     from where the pieces end when they are tiles again, up to a tile
     that starts as it was read to (`tail`). So is what a cut ends and
     could go on after it: a literal address, a run of markers, and a
     word that an address could go on from or start in, which is asked of
     the first text after it that is not all letters and digits. A token
     that ends in the attributes of a heading makes the heading one tile:
     what those attributes are is told by all of its text. Brackets,
     labels and groups of citations unite no pieces, and neither does a
     key with the bracket after it: what they are is asked of the text
     (`CiteScan`), and each piece holds its half.
   - A mark that opens raw text, written before a mark that closes it, turns
     what is between the two into raw text. The pieces between are kept as
     they were read, and the summaries tell that raw text holds them
     (`flip:long-line` and each shape like it pass A3.4).
   - A word is in one piece however long it is, and so is each of these,
     which is cut in no line: the term of a definition, the label of a
     directive, a link reference definition, a block identifier line, the
     opening line of an HTML block whose kind is told by the whole line, and
     the rest of a heading or of a title after a brace that nothing closes.
   - The first tile of a head row counts the pipes of the head row and of the
     delimiter row, which an edit in either row costs (`wide-table@start`),
     and a pipe typed or deleted in a row reads the tiles of the row after it
     again. Each piece of a cell that is cut in its text is read in a window
     of 4 KiB.
   - A line that opens a leaf kept as written is read with the lines up to
     what closes the leaf when it is edited, and frontmatter is decoded
     whole.
2. **Token gaps.** If A1.1 finds bytes no leaf event covers, the owning
   construct is fixed; the number of constructs affected is unknown until the
   test runs.
3. **Wire change.** Phase 4 replaces the MCB4 `status = 2` diff layout;
   because Swift, Kotlin and ES already decode `status = 2` in CI, Phase 4
   updates those three diff decoders in the same PR while keeping new binding
   APIs in Phase 7.

## 10. Decisions

Decided on 2026-12-03:

- **D1. Accepted: Loose.** `DialectProfile::core()` enables `LooseFlanks`. It
  is the only option that fixes the Latin LLM cases as well as CJK; it costs
  six CommonMark examples (one real nesting change, five literal-to-emphasis),
  and `DialectProfile::commonmark()` stays strict for spec output. The `_` word
  rule stays as CommonMark specifies (§6.1).
- **D2. Accepted: replace.** The four owner lists are removed in favour of
  `EditDiff::tiles`, and the MCB4 diff message is updated in the same change.
- **D3. Accepted: Rust first.** New editor surfaces (phases 1–6) settle in the
  Rust core before the bindings expose them (phase 7); phases 4 and 5 touch
  bindings only to keep existing diff decoders and shared fixture conformance
  green.
