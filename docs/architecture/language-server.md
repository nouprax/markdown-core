# Language Server Architecture

Status: implemented in `packages/markdown-core-lsp`.

The language server speaks the
[Language Server Protocol 3.17](https://microsoft.github.io/language-server-protocol/specifications/lsp/3.17/specification/)
over stdio for Markdown documents. It is a **consumer** of the parser: it is
built only from the public Rust interface that
[editor integration](editor-integration.md) defines, and every `didChange`
goes through the incremental session, so the work of an edit is the work of
the tiles that the edit changed, never a parse of the document.

## 0. Purpose and scope

| # | Requirement | How it is met |
| --- | --- | --- |
| L1 | Only the parser's public interface | A separate crate (`markdown-core-lsp`) that depends on `markdown-core` by path: the compiler refuses every `pub(crate)` item. `tests/surface.rs` also refuses the public-but-internal modules and every `#[doc(hidden)]` item (§1). |
| L2 | `didChange` is incremental | Each content change becomes one `session::Edit` committed by `Session::submit_edits`; the server's own state is updated from the returned `EditDiff` alone (§3). |
| L3 | What the server keeps after an edit equals what a fresh open keeps | Property test over seeded random edits in every adversarial shape (§7, S2). |
| L4 | Local edits do local work in the server too | The server counts the bytes it reads through the tile readers; a gate checks that typing reads a bounded number of bytes at `N` and `4N` in every shape (§7, S3). |
| L5 | Gaps in the public interface are named, not worked around through internals | §6 lists each one with the workaround that uses public items only; §6.1 is the one change the server needed in the core's contract. |

Non-goals: workspace-wide indexing across files, formatting, rename,
completion, and code actions. None of them needs more from the parser than
what §4 uses; they are out of this first scope (§8).

## 1. The public interface the server may use

The server may name these items and nothing else from `markdown_core`:

| Module | Items |
| --- | --- |
| `markdown_core::ast` | `Node`, `Kind`, `Bounds`, `Destination` and the other plain AST types; `Kind::fuse_raw`, which takes the next share of a code span, formula, comment or HTML that a cut parts, and takes the padding off a code span or formula once its last share is in (the rule the core fuses shares by) |
| `markdown_core::session` | `Session`, `Snapshot`, `Edit`, `EditDiff`, `TileDelta`, `Cause`, `Causes`, `OwnerId`, `Revision`, `Unit`, `SessionError`, `SourceText`, `TextChunks`, `Token`, `Class`, `Mark`, `MarkRole`, `MarkState`, `Partner`, `TokenOwner`, `TileNodes`, `LeafPiece`, `NodeHead`, `ContainerOpener`, `ResolvedRef`, `UnresolvedReference`, `normalize_label`, `DialectProfile`, `ProfileChoice`, `Base`, `Feature`, `FeatureSet`, `ProfileError` |

Refused, although `pub`: the modules `session::{driver, tree, scope, sum,
index, text, read, profile, features}` by path (their public items are
re-exported where they are meant to be used), `markdown_core::{oracle,
events, wire, ffi, dump}`, every `#[doc(hidden)]` item
(`Snapshot::piece_count`, `piece_bounds_at`, `shared_text_leaves`,
`Session::open_with_switches`, `set_fault_switches`), the methods that are
there for the parser's own verification (`shared_*_addr`,
`shared_index_leaves`, `host_pieces_at`), and the whole-document projections
(`Snapshot::materialize_ast`, `block_owners`), which would make an edit cost
the document. `tests/surface.rs` reads every `markdown_core::` path in the
server's sources and every call of a refused method, and fails on any.

## 2. Layers

```
stdio ─ transport (Content-Length framing)
      ─ rpc (JSON-RPC 2.0 dispatch, lifecycle)          server.rs
      ─ workspace (URI → Document, profile)             server.rs
      ─ Document (Session + Snapshot + Ledger)          document.rs
      ─ Ledger (OwnerId → parts → Facts)                ledger.rs
      ─ Facts: one read of a part, many projections     facts.rs
      ─ projections: semantic tokens, diagnostics,      features.rs
        symbols, folding, links, hover, definition,
        references, highlights, linked editing
      ─ coordinates (LSP Position ↔ UTF-8 byte)         position.rs
```

One writer per piece of state: the `Session` is written only by
`Document::apply`, and the `Ledger` only by `Document::apply` and
`Document::open`, from the `EditDiff` the session returned. Every request
reads one `Snapshot` and the ledger; no request reparses, and no request
writes.

## 3. Edits: one model

### 3.1 From `contentChanges` to `Edit`

`textDocument/didChange` carries a list of changes, each applied to the text
that the one before it left (LSP §3.17 "TextDocumentContentChangeEvent").
Each change is one transaction:

1. The range is converted to UTF-8 bytes of the current snapshot (§5).
2. `Session::submit_edits(revision, &[Edit::replace(start, end, text)])`
   commits it and returns `(Snapshot, EditDiff)`.
3. The ledger is updated from that `EditDiff` (§3.2).

A change without a range (full sync from a client that ignores the
advertised incremental kind) is turned into the same single `Edit`: the
common prefix and suffix of the old and new text are cut off, and only the
middle is replaced. There is one path into the session, `Edit`; the server
never reopens a document to apply a change.

Sequential changes are not merged into one batch: `submit_edits` takes a batch
in the coordinates of its base revision, and rebasing sequential changes into
that frame would be a second edit model in the server. A batch of `k`
changes therefore costs `k` transactions, each local.

### 3.2 From `EditDiff` to the ledger

The ledger keeps, for each tile, the facts of each **part** of it (§3.3),
keyed by the tile's `OwnerId`, which is stable across revisions. The
contract of `EditDiff` is that a tile not in `tiles` is as it was, moved by
`text_edits`; facts are stored relative to their part, and parts relative to
their tile, so an unchanged tile needs no update at all.

For each `TileDelta`:

- `after == None`: the tile is gone; its entry is removed.
- `before == None`: the tile is new; all its parts are read (§3.3).
- both: `touched` is the part of the tile that reads otherwise. Parts that end
  at or before `touched.start` are kept; parts that start at or after the
  old start of the unchanged tail (`before.len() - (after.end - touched.end)`)
  are kept, and they move with the end of the tile; the others are dropped
  and the gap is filled by reading parts again (§3.3), dropping any kept part
  that a new read overlaps.

The parts of a tile are a balanced tree (a treap with random ranks), and each
node holds the bytes of its subtree and, for each projection of §3.4, how many
parts below it have facts for it. A part stores its length, not its start, so
keeping the parts after `touched` moves them without visiting them: an edit
is two splits and a merge, `O(log P)` for the `P` parts of the tile, plus
the parts it reads. A request walks only the subtrees that meet its bytes
(`Meets`) or that hold its projection (`With`), `O(log P + k)` for `k` parts.
`tests/locality.rs` counts the nodes an edit visits (`Ledger::steps`) beside
the bytes it reads (`Ledger::read_bytes`).

The order of tiles is never stored: `Snapshot::tile_index_of(owner)` and
`tile_owner_at(index)` give it in `O(log B)` when a projection needs it.

### 3.3 Parts

A tile is a whole line or more, however long. `Snapshot::tile_nodes_in(tile,
bounds)` and `tile_tokens_in(tile, bounds)` read the least part of the tile
that is read alone and holds `bounds`, and `TileNodes::bounds` tells which
part that is. The ledger fills a gap `[from, to)` of a tile by reading the
part that holds the empty bounds `from..from`, keeping it, and going on from
its end until `to`. A short tile is one part; a 50 KiB line is about fifty.
After an edit in a long line only the part that `touched` names is read.

### 3.4 Facts: one read, many projections

A part is read once, as `(TileNodes, Vec<Token>)`, and turned into one
`Facts` value, from which every projection reads:

| Fact | From | Used by |
| --- | --- | --- |
| `tokens: Vec<SemanticToken>` (bytes, type, modifiers) | each `Token`, typed by the kinds of the nodes and heads that own it | semantic tokens |
| `flags: Vec<Flag>` | `MarkState::{Unclosed, Unmatched}` delimiters; an `Unclosed` delimiter of a fenced block (a fenced `CodeBlock`, a `FormulaBlock`, a `DirectiveBlock`, as a node or a head of `path`) is its unclosed fence, one flag | diagnostics |
| `has_unresolved: bool` | a `MarkState::Unresolved` bracket (`Open`, `Close`) in the part | the `Brackets` index: the tiles that a document-wide pass asks `Snapshot::unresolved_around` of |
| `headings: Vec<HeadingFact>` (bytes from its opener to the last token it owns, and the text it shows) | a `Heading` node, or a `Heading` head of a cut heading, and what its inline nodes show: the literals of `Text`, `Code` and `Formula` (escapes and entities resolved; a code span or formula cut in parts is a `Shown::Raw` share, fused by `Kind::fuse_raw` once whole), the label or else the target of a `CrossLink` / `CrossEmbed`, `#` and the name of a `Topic`, and a space for a `SoftBreak` / `LineBreak` (a link's destination, title and label are not text) | document symbols, folding |
| `links: Vec<LinkFact>` | every `Link` / `Embed` node (`Destination::Url`, `Destination::Reference`, `Destination::Cross`); a label is resolved through `resolve_reference` when the request comes, and a cross destination is no document link | document links, hover (the whole link, followed through the parts it spans) |
| `labels: Vec<LabelFact>` | `Link` / `Embed` nodes whose destination is a label | definition, references |
| `definitions: Vec<DefinitionFact>` (bytes, label as written, destination, title) | `Reference` nodes | definition (the one whose `normalize_label(label)` is the target's), references, hover |
| `opens: Vec<u16>` | heads of `path` with an `opener` | folding |

The type of a token is the innermost categorised kind among the heads of
`path` that own it (`TokenOwner::Container(depth)`) or among the ancestors in
`nodes` of the node that owns it (`TokenOwner::Node(ordinal)`, a pre-order
ordinal). The modifiers add what the token is to its node (`delimiter`,
`prefix`, `literal`), its delimiter state (`unclosed`, `unmatched`,
`unresolved`) and the outer styles it is in (`heading`, `emphasis`, `strong`,
`strikethrough`, `link`). Plain paragraph text and `Space` tokens are not
emitted.

An unresolved full or collapsed reference (`[text][label]`, `[label][]`)
is the core's to tell, with three queries that read the same records:

- `Snapshot::unresolved_at(tile, part)`: those of the tile that meet `part`
  (absolute bytes). The core reads the pieces that hold the part, those that
  their brackets span, those of the pairs around them, and those of a pair
  side by side with them (`[a]` and `[b]` across a cut), and no more:
  `O(log B + part)` a level of pairs around the part, as the other readers of
  a part of a long line are. Requests at one position use it.
- `Snapshot::unresolved_in(tile)`: those with bytes in the tile, which
  includes those whose brackets are on other lines around it (`[a][` and `]`
  around a line `z`): `unresolved_at` over the whole tile.
- `Snapshot::unresolved_around(tile)`: the run of tiles that the brackets of
  the tile span, in which each bracket pairs, and every reference of the run.
  A document-wide request asks one tile of each run with brackets (the
  `Brackets` index) and goes on after it, so that brackets spanning many
  lines are read once, not once a tile.

Each is an `UnresolvedReference`: its whole, its label, and the key a
definition names it by. The key is read as the parser reads a label: on lines
in containers, with no container prefix (`> [a][b` and `> c]` is `b c`), so
the server never slices the label again to match definitions and usages. The
parser records, where it marks a bracket `Unresolved`, what the bracket is (an
`[` that is plain or not, an image's, a footnote call's), and where an inline
note opens and closes and a link forms, which wall pairs off; the tree sums
those records (`Bares`: the brackets that find no partner in a stretch, and
whether it has any), so a stretch with none is passed in `O(log B)`, and so
is one whose only marks are links that formed or inline notes where no `[` of
no construct is open, as those wall off no pair (the sublinear gate reads the
shape `long-links-unresolved`). A run with fewer than four brackets of no
construct holds no reference and is answered from its summary. The core
pairs the records when it is asked, with no node made and no text parsed
again. The answer is the parser's own: `tests/edits.rs` asserts, against an
oracle that defines each label (`[ label]:`) and parses again, that a
reference is listed exactly when a definition of its label makes a link or an
image of it, and that every tile and every byte of it tells those of the
document that meet it. A link longer than a part is read as a share in each
part. Each share tells whether the link opens in its part (it holds the
link's own opening bracket, or text of the part comes before it) and whether
it closes there (it holds the closing bracket, or ends before the part does).
`facts::whole` reads the parts in order: the shares that a part does not open
join, outer before inner, the links that the part before leaves open, whatever
is between them (a container prefix, an indent), so document links and
references count one link once, in `O(N)`. What is reported does not depend
on where the tile is cut.

The ledger keeps one index per document-wide projection: the set of owners
whose facts hold flags, brackets, headings, links, labels, definitions or
openers. A
document-wide request (diagnostics, symbols, folding, links, references) walks
its set, orders the owners by `tile_index_of`, and costs `O(F log B)` for `F`
tiles with such facts, not `O(B)`.

## 4. Features and the interface each uses

| LSP method | Public interface | Cost |
| --- | --- | --- |
| `initialize` | `DialectProfile::from_choice`, `Feature::ALL` | — |
| `didOpen` | `Session::open`, `tile_count`, `tile_owner_at`, `tile_nodes_in`, `tile_tokens_in` | `O(n)`, once |
| `didChange` | `SourceText::{line_start, to_unit, to_byte}`, `Session::submit_edits`, `EditDiff`, `tile_index_of`, `tile_bounds_at`, `tile_nodes_in`, `tile_tokens_in` | `O(log n)` per change + the parts that `touched` names |
| `publishDiagnostics` (after each change) | ledger, `tile_index_of`, `tile_bounds_at`, `unresolved_around`, `SourceText` | `O(F log n)`, and the pieces of the tiles with `Unresolved` brackets |
| `semanticTokens/full` | ledger, `tile_owner_at`, `SourceText::{line_at, line_start, to_unit}` | `O(T log n)` for `T` tokens: the size of the answer |
| `semanticTokens/full/delta` | the previous answer, kept per document | `O(T)` compare, one edit |
| `semanticTokens/range` | `tile_at_byte`, the ledger | `O(log B + range)` |
| `documentSymbol` | ledger headings, `tile_index_of`, `tile_bounds_at` | `O(H log n)` |
| `foldingRange` | ledger headings and opens, `container_bounds` | `O(F log n)` |
| `documentLink` | ledger links | `O(L log n)` |
| `hover` | `tile_at_byte`, the ledger parts that meet the position (links, definitions), the parts before and after through which the link goes on, `resolve_reference` | `O(log B + log P + K)` for a link of `K` parts |
| `definition` | `tile_at_byte`, ledger labels of the parts at the byte (`Meets`), `unresolved_at`, `resolve_reference`, `tile_index_of`, ledger definitions of the target tile | `O(log B + part)`: the innermost label wins, and a link that holds the byte wins over one that only ends at it. Where a resolved link and an unresolved reference are both around the byte in the same way, the later start is the inner: when the resolved one opens in its part the starts tell with no query; when it goes on from a part before that the unresolved one also starts before, one ledger query at the start of the unresolved one counts the resolved links that hold that byte and go on past their part, and links nest, so the resolved one holds the unresolved one exactly when that count is at least its depth at the byte |
| `references` | as `definition` for the label at the byte (or the definition there), the `Labels` index, `unresolved_around` over the `Brackets` index, `normalize_label`, `resolve_reference` | `O(U log n)` for `U` tiles with labels or brackets; a label nothing defines lists the unresolved references with that key |
| `documentHighlight` | `tile_at_byte`, `tile_tokens_in`, `partner_at` | `O(log B + part)`: the part of each delimiter |
| `linkedEditingRange` | as `documentHighlight`, for pairs whose two delimiters are the same text (`**`, `~~`, `` ` ``, fences) | as above |
| `workspace/didChangeConfiguration` | `Session::set_profile` | whole document: the one fallback the session allows |

Diagnostics:

| Code | Severity | When |
| --- | --- | --- |
| `unresolved-reference` | Warning | a full (`[text][label]`) or collapsed (`[label][]`) reference whose label no definition names. A shortcut `[label]` is ordinary text when nothing defines it, so it is not reported. |
| `unclosed-fence` | Warning | a fenced code block, formula block or directive that no fence closes: its opening fence, a delimiter with `MarkState::Unclosed` that the block owns |
| `unclosed-delimiter` | Hint | any other delimiter with `MarkState::Unclosed` |
| `unmatched-delimiter` | Hint | a delimiter with `MarkState::Unmatched` |

## 5. Coordinates

- The server offers `positionEncoding` `utf-8` when the client lists it, and
  `utf-16` (the protocol default) otherwise. `utf-32` is not offered (§6, G4).
- The session works in UTF-8 bytes (`Unit::Utf8`); the server converts at the
  edge, as the editor integration architecture asks (§6.3 there):
  `byte = to_byte(to_unit(line_start(line)) + character)`, and back through
  `line_at` and `to_unit`. All conversions are `O(log n)`.
- Line breaks are `\n`, `\r\n` and `\r`, the same three that LSP counts and
  that `SourceText::line_at` counts.
- A `character` past the end of its line is the end of the line (LSP), and a
  `line` past the last line is the end of the document.
- Semantic tokens never span a line: a token that does is split at each line
  break.

## 6. Gaps in the public interface

Each gap is met with public items only; none is met by reaching into the
crate. G1, G2, G7 and G9 are closed in the core:
`Snapshot::partner_at(tile, offset)` reads the part of each delimiter (G1),
`session::normalize_label` is public (G2), the head row of a cut table is
an opener whose end no piece reads (G7), and `Snapshot::unresolved_at`,
`unresolved_in` and `unresolved_around` tell the unresolved references as the
parser reads them (G9).

| # | Gap | Effect on the server | Proposed public addition |
| --- | --- | --- | --- |
| G3 | Only `Reference` definitions resolve through the session (`resolve_reference`); footnotes, cross links and citations have no resolver. | `definition` and `references` cover link references, not footnotes. | `Snapshot::resolve_footnote(label)` with the same contract. |
| G4 | `Unit` has `Utf8` and `Utf16`, not UTF-32. | The server does not offer `positionEncoding: utf-32` (allowed: UTF-16 is the mandatory default). | `Unit::Utf32` in `SourceText::to_unit` / `to_byte`. |
| G5 | `Feature` has a code (`Feature::code`) but no public name. | Profile settings name features by the `Debug` text of `Feature`, which is the name in `docs/specs/features.json`, or by code. | `Feature::name()` and `Feature::from_name()`, generated from `features.json` like the code table. |
| G6 | `SourceText` has `line_start` but not the end of a line before its break. | The server reads at most the two bytes before the next line start to find it. | `SourceText::line_end(line)`. |
| G8 | A field of a container that every tile in it shows (the info string of a code block, the alignments of a table, whether a list is tight) lists each tile of the container with `Cause::Container`, and a tile listed must be read again. | Typing in the info string of a fenced block reads every line of the block, `O(block)` (`tests/locality.rs` asserts it, so the gate tightens when the core does). | Say in the `TileDelta` which depth's fields changed, so that a host that does not show them can skip the read. |

### 6.1 The one change in the core: `touched` is exact for every part

`TileDelta::touched` promised that what is outside it in the tile has the
bytes and the tokens it had. A host that keeps what it read of each part needs
more: each part outside `touched` reads as it did — its path, its nodes, its
share of a leaf, its tokens. The equivalence test S2 found three ways that
failed, each a field that a part copies from a node around it: the kind of a
block cut in parts (a paragraph that a line after it makes a setext heading),
the column of the first cell of a part of a row (after a `|` is typed before
it), and the fields of a citation that parts of its suffix hold.

The core tells those parts from the summaries of the tree, with no part
read (L4 never calls L5): a piece is told by its own record, which now
counts the cells before it in its row (`own_mark`), and by the containers
around it (`Reader::around`), whose shells carry where each is so that a
block cut in parts is compared at the same place on both sides (`shelled`).
`touched` then spreads to the pieces whose text the change goes on into,
found by the tails and heads of the piece and by the openers and closers of
the summaries (spans, pairs and raw text), `O((1 + enter) log B)`. The core's
diff check (`tests/diffs/mod.rs`, A2.1) compares every part outside
`touched`, and `a_paragraph_that_becomes_a_heading_reads_otherwise_whole` in
`tests/edits.rs` is the setext case. A citation cut in parts reads in each
part with the fields of its group (`Node::tail_shell`, `Node::seal`), which
`citations_read_in_parts_have_the_fields_of_their_group` asserts.

## 7. Acceptance criteria

Every criterion is a test in `packages/markdown-core-lsp/tests` and runs in CI.

- S1 Surface (`tests/surface.rs`): every `markdown_core::` path in
  `src/` is in the allow list of §1; no `#[doc(hidden)]` item is named.
- S2 Equivalence (`tests/equivalence.rs`): for each shape of
  [editor integration §7](editor-integration.md#7-acceptance-criteria) that
  the server reads (paragraphs, long-paragraph, long-line, tight-list,
  headings, nested-list, callout-blocks, table-rows, wide-table, fenced-code,
  footnote-blocks, definition-blocks, remote-reference, cjk-paragraphs) and
  for seeded random edits sent as LSP changes in UTF-8 and UTF-16, after every
  change the ledger, the semantic tokens, the diagnostics, the symbols, the
  folding ranges and the document links (`textDocument/documentLink`) equal
  those of a document opened fresh on the same text. What the server shows
  does not depend on where tiles are cut: each shape and long-line documents
  read in short parts show the same symbols, document links and
  diagnostics, and the same hover, definition and references at each
  position, as read in parts of the usual size.
- S3 Locality (`tests/locality.rs`): typing one character at the start,
  middle and end of each shape reads at most 4 KiB through the tile readers
  (the server counts them), and the most of them does not grow from `N` to
  `4N`. The place that G8 names is asserted to grow, so that the gate
  tightens when the core closes it.
- S4 Protocol (`tests/protocol.rs`): a framed session over in-memory pipes
  runs `initialize`, `didOpen`, `didChange` (incremental and full),
  every request of §4, `shutdown` and `exit`, with LSP error codes for
  requests before `initialize` (`-32002`), unknown methods (`-32601`) and bad
  params (`-32602`).
- S5 Coordinates (`tests/position.rs`): UTF-16 surrogate pairs, `\r\n`, lone
  `\r`, positions past the end of a line and of the document.

## 8. Not in this scope

- Workspace-wide features (links between files, a workspace symbol index).
- Rename, completion, formatting, code actions.
- Footnote and cross-link navigation (G3).
- Requests served off the main thread: `Snapshot` is `Send + Sync`, so a pool
  could serve reads while the writer commits; the first version serves every
  message in order on one thread.
