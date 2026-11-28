# C specification fixtures

This directory is the single source of truth for C parser correctness
fixtures. Each tracked `.txt` file uses the CommonMark 32-backtick example
format: Markdown input, a `.` separator, and the reviewed canonical AST dump
the one dialect produces. Every example parses exactly as a consumer's
document does: the dialect has no switch, and neither does the runner. A fence
tag (`table`, `footnotes`, `directive`, ...) classifies the example for the
oracle corpora, which select `tagged` or `untagged` examples, and selects
nothing; `disabled` is the one tag the runner acts on.

Inputs write a tab as `→` (U+2192), NUL as `␀` (U+2400), and a carriage
return as `␍` (U+240D). A `␃` (U+2403) ending the last input line means the
input ends there, without a final line ending; every other input ends with
one.

`coverage.txt` is generated: the inputs of the minimal test set
(`scripts/correctness/minimal.mjs --write`) that no other fixture holds. The
fixtures together reach every state-machine transition of the Rust parser's
coverage closure (`scripts/correctness/closure.mjs`), recorded in
`packages/markdown-core-rs/tests/edges.txt`; `pnpm check:rust-coverage`
holds them to it.

The directive and formula fixtures are the product's reviewed extension
requirements. CTest executes their input and expected blocks directly. The
upstream cmark-gfm and remark/micromark parity gates reuse selected **input**
blocks from these same files, but derive the other parser's output
independently; they never treat our stored expected dump as external evidence.

Do not mirror these files under `specs/` or another package. Cross-platform AST
contract cases belong in `specs/canonical-ast/`; external authority pins and
deliberate differences belong under `specs/oracles/`; position findings belong
in their ledger directories. `scripts/audit/check-test-topology.sh` forbids golden
fixture mirrors inside the oracle policy tree.

`spec_runner --rewrite` is a maintenance command, not an acceptance mechanism.
Every generated dump change must be reviewed together with the parser or AST
contract change that caused it.

The [O10 module manifest](../../../../docs/plans/2026-09-09-obsidian-evidence-closure.md#module-and-fixture-ownership)
maps each OFM fixture file, and every example it owns, to its normative module.
It also names the shared canonical cases and integration evidence; CTest and
the canonical manifest remain the executable case registries.
