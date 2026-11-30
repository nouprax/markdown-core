# Incremental parsing rewrite: progress record

Design: [incremental parsing](../architecture/incremental-parsing.md).
Targets: [`specs/incremental`](../../specs/incremental). Branch:
`claude/project-thread-scdc4s`. Base revision: `120ddeb` (Rust core, no
session; 3.0.0 unreleased).

Each stage below records what changed, the commands run with their results,
what is unfinished, and the next command. The newest stage is last.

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
