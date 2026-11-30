# Incremental parsing rewrite: progress record

Design: [incremental parsing](../architecture/incremental-parsing.md).
Targets: [`specs/incremental`](../../specs/incremental). Branch:
`claude/project-thread-scdc4s`. Base revision: `120ddeb` (Rust core, no
session; 3.0.0 unreleased).

Each stage below records what changed, the commands run with their results,
what is unfinished, and the next command. The newest stage is last.

## Work items

- [x] Stage 0: contract, API, error contract, target cases (red)
- [x] Stage 1: inventory, oracle, corpora, difference ledger, migration map
- [x] Stage 2: rope, persistent pieces, order keys, replay and splice, body reuse
- [x] Stage 3: three-way equality (oracle ↔ new full ↔ incremental)
- [x] Stage 4: definition dependencies, remote owners, random trails (20 × 100, 100 × 500)
- [x] Stage 5: default entry switched, work gates, timing, fault injection
- [x] Profile switch for cross links (P01)
- [ ] Rule registry (`RuleId`, families, `StateName::Rule`, registration tests): not built
- [ ] Edit entry points in the Swift, Kotlin and ES bindings: not built (Rust API only)

## Stage 0: target contract

- Read: `parser.rs`, `tokenizer.rs`, `construct/document.rs`, `flow.rs`,
  `subtokenize.rs`, `choice.rs`, `heading.rs`, `to_ast.rs`, `ast.rs`,
  `ffi.rs`, `wire.rs`; the dialect and AST contracts; the C-era plans
  (`2026-09-29-incremental-*.md`, superseded: the C engine and its session
  were removed in 3.0.0, `CHANGELOG.md`).
- Found: no edit entry point exists in the Rust core or any binding; the
  bindings call `markdown_core_wire_parse` only. There is no in-repo edit
  consumer.
- Added: the design record; `specs/incremental/targets.json` (E01–E09, P01,
  hand-written); `src/session/mod.rs` (API contract, every entry
  unimplemented); `tests/incremental_targets.rs` (one test per case) and a
  JSON reader for tests (`tests/support/json.rs`, no new dependency).
- Ran: `cargo test --release --test incremental_targets` → 0 passed, 11
  failed (every case panics in `Session::open`: not implemented). Expected.
- Baseline: `cargo test --release` on `120ddeb` → fixtures 4199/4199,
  returns ok, names ok, upstream ok.
- Next: stage 1 (inventory, ledger, corpus), stage 2 (engine).

## Stage 1: inventory and ledger

- Written last, from what stages 2–4 established:
  [inventory](../architecture/incremental-inventory.md) (couplings across
  a clean boundary, reads past the cursor, oracles and corpora, migration
  map) and the [difference ledger](../../specs/incremental/ledger.md) (L1–L3).
- Renamed for the crate's naming rule: `tests/incremental_targets.rs` →
  `tests/incremental_cases.rs`, `tests/support/json.rs` →
  `tests/support/notation.rs`, `session/segment.rs` → `session/phase.rs`.

## Stage 2: the engine

- Block phase as pieces (segments): `parser::block` stops at a clean
  boundary (`construct/document.rs`: `clean`, `opens`, `cut`); reads are
  recorded (`ParseState::read`).
- `session/text.rs` (rope), `session/tree.rs` (persistent AVL with measures),
  `session/index.rs` (persistent maps and sets, order keys),
  `session/inline.rs` (hosts parsed alone, memo by key and answers),
  `session/mod.rs` (open, edit, splice, index, projection), `profile.rs`.
- Ran: `cargo test --release --test incremental_cases` → 10 passed, 1 failed
  (E05 `hostFragments`, a target error; ledger L1, fixed with the user's
  approval) → 11 passed.

## Stage 3: equality

- `tests/incremental_equivalence.rs`: oracle ↔ `parse` ↔ open on 4199
  examples; 35 441 scripted edits (each example typed line by line, its first
  six lines taken out and put back), each compared with a fresh open.
- `examples/differential.rs -- 11 100000` → 0/100000 differ;
  seeds 2–7 before → 0 of 550 000.
- Found and fixed: the recursive `Node` clone overflowed the 256 KiB stack
  of `tests/depth.rs` (now iterative).

## Stage 4: non-local correctness

- Dependency index, remote owners, winner changes (E03, E06).
- `tests/incremental_random.rs`: 20 × 100 → ok; `-- --ignored` 100 × 500 →
  ok (11 s); `HISTORY_SEEDS=5000..6000` 1000 × 500 → ok (114 s).
- Found by the trails and fixed: reach kept on the piece, not the shared
  body (seed 1 step 78); block look-ahead helpers now record their reads
  (seed 8 step 89, ledger L3); `label_follows` stops at a blank line (seed
  1089 step 295, ledger L2); windows sliced by byte, not character.

## Stage 5: switch, gates, faults

- `markdown_core::parse` (and `wire::parse`, the C ABI) run
  `session::parse`; the continuous parse is `markdown_core::oracle`.
- Gate D, `tests/incremental_work.rs`: 1k, 10k, 100k paragraphs, four edits
  each: 0 full parses, 0 fallbacks, ≤ 1 inline host, ≤ 16 block lines, piece
  and rope nodes copied ≤ 4·bits(n) + 8 → ok.
- Gate E, `cargo run --release --example bench` (10 000 paragraphs, 500
  edits): new full p95 457 ms, incremental p95 0.226 ms, ratio 0.0005 (gate
  ≤ 0.20). One-shot `parse` p95 313 ms, oracle p95 263 ms.
- Gate G, `tests/incremental_faults.rs`: short reach, stale answers, no
  remote owners, reuse by events alone: each caught within 40 seeds; no
  fault: 40 seeds clean.
- Repository rules: `tests/names.rs` (no `g`, `j`, `y` in names) → ok after
  renaming the API (`edit`, `reprofile`, `host_parts`, `Delta`, pieces);
  `cargo clippy --all-targets` (pedantic) → 0; `cargo fmt --check` → ok;
  `scripts/build/create-swift-parser.sh --check` → ok after rebuilding the
  tracked framework; `scripts/audit/check-test-topology.sh` → ok.
- Unfinished: the two open work items above.
- Next: `cargo test --release` on the merged head; then bind `Session` in
  the C ABI if an editor consumer needs it.

## Review follow-up (PR #531)

- CI: rustfmt and prettier formatting; the recursion audit
  (`scripts/tools/check-rust-recursion.mjs`) found new call cycles. Node
  equality in `same_structure` now compares dumps; the session's bounded
  cycles (AVL join and split, balanced build, key spreading, Tree drop,
  Node clone) are recorded in `scripts/tools/rust-recursion.json`.
- Review: an inline memo key copied the bytes to the next blank line, so
  4 000 headings on consecutive lines held Θ(n²) key bytes. A key now holds
  the host's own lines; `label_follows` records what it reads past them,
  and a memo hit checks those bytes (`Host::tail`, `Host::ends`).
  `tests/incremental_work.rs` `close_headings`: key bytes ≤ 2 × text.
- Review: `Text::counts_to` at the LF of a CRLF counted the CR as a line
  ending (`line_column` underflowed); fixed, unit test `inside_crlf`.
- Review: a semantic delta for a reused body under a fresh key reported its
  new range as the old one; the old start now maps back through the edits
  (`mapped_back`); test `moved_owner` (failed before the fix).
- Ran: `cargo test --release` → ok; `incremental_random -- --ignored` 100 ×
  500 → ok, `HISTORY_SEEDS=5000..5400` → ok; `differential -- 11 30000` →
  0 differ; clippy, fmt, recursion audit, linear cost, test topology, Swift
  framework `--check` → ok.
- Review: the cells of a wide table each copied their whole row into a key
  (Θ(columns²) bytes). Key bytes are now `Shared`: one copy per line range,
  hashed once, the hosts on those lines holding it, and a memo hit reusing
  the old copy; lines are scanned once for all hosts on them. Test
  `wide_table` (800 columns): key bytes ≤ 2 × text. `node_at` now finds
  frontmatter (test `frontmatter_at`). Gate E after: ratio 0.0005.
