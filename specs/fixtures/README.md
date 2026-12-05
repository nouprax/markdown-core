# Specification fixtures

This directory is the single source of truth for parser correctness fixtures.
Each tracked `.txt` file uses the CommonMark 32-backtick example format:
Markdown input, a `.` separator, and the reviewed canonical AST dump the one
dialect produces. Every example is read with the core profile, as a
consumer's document is by default, and the runner has no switch. A fence tag
(`table`, `footnotes`, `directive`, ...) classifies the example and selects
nothing; `disabled` is the one tag the runner acts on. The Rust fixture suite
(`packages/markdown-core-rs/tests/fixtures.rs`) runs every example.

What a document reads with a feature turned off, or with CommonMark and one
feature, is stated in `specs/profiles`: one file a feature, each input read
with the feature on and off.

Inputs write a tab as `→` (U+2192), NUL as `␀` (U+2400), and a carriage
return as `␍` (U+240D). A `␃` (U+2403) ending the last input line means the
input ends there, without a final line ending; every other input ends with
one.

`coverage.txt` holds inputs that reach parser transitions no other fixture
reached when it was written; its examples are reviewed like any other.

Do not mirror these files under `specs/` or another package. Cross-platform AST
contract cases belong in `specs/canonical-ast/`; the upstream specification
texts belong under `specs/upstream/`.

`upstream-pandoc.txt` and `upstream-obsidian.txt` are the upstream spec tests
of the Pandoc User's Guide and the Obsidian Help: their inputs are the
documents' own examples, copied verbatim, plus examples completed from the
documents' prose, and each note cites its source.
`upstream-cjk-friendly.txt` holds test inputs of the CJK-friendly
specification, copied verbatim; its header says what was copied and which
examples read otherwise under that specification.

Every dump change must be reviewed together with the parser or AST contract
change that caused it.

The [O10 module manifest](../../../../docs/plans/2026-09-09-obsidian-evidence-closure.md#module-and-fixture-ownership)
maps each OFM fixture file, and every example it owns, to its normative module.
It also names the shared canonical cases and integration evidence; the fixture
files and the canonical manifest remain the executable case registries.
