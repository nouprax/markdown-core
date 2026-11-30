# Incremental parsing: inventory

[Design record](incremental-parsing.md) · [Difference ledger](../../specs/incremental/ledger.md) · [Progress record](../plans/2026-11-30-incremental-rewrite-progress.md)

Stage 1 of the rewrite: what in the grammar crosses lines, what crosses
blank lines, how each crossing is kept inside one piece (segment), the
corpora and oracles that check it, and the map from the old entry points
to the new ones.

## 1. Couplings across a clean boundary

A piece ends at a line start after a blank line when no container is open
and the flow is idle (`construct/document.rs`, `clean` and `opens`). The
constructs below can relate a line to lines before a blank line; each is
kept inside one piece.

| Coupling | Where | How it is kept in one piece | Evidence |
| --- | --- | --- | --- |
| List items group siblings across blank lines (loose lists) | `construct/list_item.rs` resolver | no cut while the root container of the last line was a list item (`Document::root`) | fixtures (lists), random trails |
| Definition lists group bodies across blank lines | `construct/definition_body.rs` resolver, `definition_term::near` | no cut while the root was a definition body; `near` looks two lines ahead and records the bytes | trail seed 8 (found and fixed, stage 4) |
| A `#id#` identifier line names the list, callout or table before it, after a blank line | `to_ast::anchor_line` | `opens` refuses a cut before a `#…#` line | sanity check: removing the guard gives 66/20 000 differences |
| Properties (front matter) only at byte 0 | `construct/frontmatter.rs` | frontmatter only when the tokenizer starts at index 0 | fixtures (properties) |
| A shortcut reference is not one when a link label follows (`[a][b]`) | `label_end::label_follows` | the scan stops at a blank line (ledger L2) | trail seed 1089 (found and fixed, stage 4) |
| Link and footnote definitions resolve references anywhere | inline phase, `label_end` | not kept in one piece: the dependency index (label → asking pieces) re-inlines remote owners | E03, E06, random trails |

## 2. Reads past the cursor

The tokenizer records every byte it is fed. These block-phase helpers read
raw bytes past the cursor and record the furthest byte they examine (stage
4; before, a piece could miss an edit that changed what it read):

| Helper | Reads |
| --- | --- |
| `definition_term::start` | to the end of the line |
| `definition_term::near` | the next line, or the one after a blank line |
| `heading_atx::sequence_ends` | the run of `#` and the byte after it |
| `heading_setext::shaped` | the underline line |
| `raw_flow::ticked` | the rest of the fence line |
| `table::celless` | the rest of the row line |
| `block_identifier::end` | whether the input ends at the cursor |

Inline helpers that read raw bytes (`attention::near`, `autolink_literal`,
`citation::escaped`, `label_end::label_follows`, `topic`, `cross_link`) look
back at most to the line start and ahead at most to the next blank line; all
but `label_follows` stop at the end of the host's own lines. The inline memo
key covers the host's lines (`session/inline.rs`, `key`); `label_follows`
records the bytes it examines past them, and a memo hit requires those bytes
(and the end of the input, when examined) to be the same. A line ending and
the end of the input right after the host's lines are alike to them.

## 3. Oracles and corpora

| Kind | What | Where |
| --- | --- | --- |
| spec_expected | E01–E09, P01, hand-written | `specs/incremental/targets.json` |
| spec_expected | 4199 enabled fixture examples, reviewed | `specs/fixtures/*.txt` |
| legacy_observed | the continuous parse (`oracle::parse`) | `src/lib.rs`, `src/parser.rs` |
| differential corpus | documents from 62 syntax pieces and 7 separators | `tests/support/trail.rs`, `examples/differential.rs` |
| benchmark corpus | N paragraphs `p{i:06} *words* words [link](/u) words` | `examples/bench.rs` |
| work corpus | N paragraphs `p{i:06} words words words` | `tests/incremental_work.rs`, E07 |

## 4. Migration map

| Before (`120ddeb`) | After |
| --- | --- |
| `markdown_core::parse` → `parser::parse` (one tokenizer) | `markdown_core::parse` → `session::parse` (pieces, nothing kept) |
| `wire::parse` → `crate::parse` | unchanged call, new path under it |
| `ffi::markdown_core_wire_parse` (Swift, Kotlin, ES bindings) | unchanged call, new path under it |
| `parser::parse` | `oracle::parse` (tests and examples only) |
| no edit entry point | `session::Session::{open, snapshot, edit, reprofile}` (Rust only; no binding exposes it yet) |
| `subtokenize` over the whole document | per host, alone (`session/inline.rs`), the same subtokenizer |
| `Node` derived `Clone` (recursive) | iterative `Clone` (deep trees clone on a small stack, `tests/depth.rs`) |
