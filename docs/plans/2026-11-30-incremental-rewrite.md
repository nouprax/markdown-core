# Incremental Parsing Architecture Rewrite Plan

This plan tracks the staged execution, verification commands, defect/divergence
ledger pointers, and recovery state for rewriting `packages/markdown-core-rs`
into a true incremental parsing architecture while preserving 100% canonical AST,
`MCB4` wire, C ABI, and downstream binding compatibility.

## Stage Checklist

- [x] Stage 0 (Target Contract): Author `docs/architecture/incremental-engine.md`, machine-readable target contract fixtures `specs/incremental-target/fixtures.json` (`E01`–`E11` + `W01`–`W04`), public `crate::session` API & error skeleton, and executable acceptance suite `packages/markdown-core-rs/tests/contract.rs` proving `spec_expected` independence and reporting expected RED failure on unimplemented session entry points.
- [x] Stage 1 (Discovery & Migration Freeze): Generate complete machine-readable grammar rule table (`specs/incremental-target/profile-rules.json`), shared-trigger conflict precedence graph (`specs/incremental-target/conflict-dag.json`), legacy observation baseline & divergence ledger (`specs/incremental-target/migration-ledger.json`), symbol migration map, isolated legacy oracle, and deterministic benchmark corpus.
- [x] Stage 2 (Vertical Slice): Implement persistent B-tree `TextStore` + `PositionMap` (`UTF-8` & `UTF-16`), `DialectProfile` DAG validator & dispatch compiler, `BlockTree` sum-tree with relative offsets & `CheckpointState`, `ParseDriver` scheduler, `InlineLevel` segmented host runner, and `EditDiff`; wire `Paragraph`, `Callout` (`>`), `FencedCode`, and `Emphasis` end-to-end with shared `Arc` verification and reuse-disable negative tests.
- [x] Stage 3 (Full Dialect Equivalence): Wire all 28 dialect modules across container/block, inline lexical, delimiter, bracket, post-text, `RelationIndex` (`Reference` & `Footnote`), `DialectProfile` feature toggles, custom test-rule registration, and canonical `ast::Node` + `MCB4` projection; achieve zero difference across all 4,199 fixtures, 676 upstream examples, and `new_full <-> incremental`.
- [x] Stage 4 (Non-Local Correctness & Gates): Complete multi-interval replay splicing (`E07`), lookahead reach invalidation (`%%`, `:`, `#id#`, Setext, pipe `Table`), remote dependency winner shadowing & retraction (`E03`, `E06`), seeded random edit history fuzzer (20×100 CI + 100×500 long run with shrinker), `1k`/`10k`/`100k` locality workload gates, and fault-injection mutation tests (Spec §7.2.G).
- [x] Stage 5 (Cutover & Final Verification): Route production `markdown_core::parse`, `wire::parse`, and `ffi::markdown_core_wire_parse` through the new core; remove temporary production dual-tracks (keeping legacy strictly in isolated test oracle); rebuild `MarkdownCoreWire.xcframework` and WASM/JNI targets; run Rust, ES (Node + Headless Chrome), Kotlin (JVM, Android Host, LinuxX64, consumers), Callgrind linearity, recursion audit, repository hygiene audits, and end-to-end `p50`/`p95` benchmarks.

## Recovery State & Active Next Step

- Current active stage: Stage 5 final verification and repository audit gates.
- Verification commands:
  - `cargo test --locked` (in `packages/markdown-core-rs`)
  - `FUZZ_SEEDS=100 FUZZ_STEPS=500 cargo test --release --locked --test edits seeded_random_edit_sessions_with_shrinker`
  - `cargo run --release --locked --example bench_edits`
  - `scripts/audit/check-repository.sh`
