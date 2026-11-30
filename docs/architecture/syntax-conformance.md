# Syntax conformance

[Documentation](../specs/README.md) · [Testing architecture](testing.md)

The [syntax guide](../specs/dialect.md) defines Markdown Core's language. The
[canonical AST contract](../specs/canonical-ast.md) defines its public values.
Tests check those contracts; implementation plans and third-party output do not
silently replace either one.

## Where evidence lives

| Material | Owner | Purpose |
| --- | --- | --- |
| Reader examples and boundary rules | `docs/specs/dialect/` | Explain accepted syntax and parsed results. |
| Machine kind/field inventory | `docs/specs/canonical-ast.json` | Check all public projections and documentation tables. |
| Shared input/AST pairs | `specs/canonical-ast/` | Verify the same contract independently on every platform. |
| Element correctness fixtures | `specs/fixtures/` | Assert exact source-to-AST behavior, including malformed and composed cases. |
| Upstream specifications | `specs/upstream/`, `specs/fixtures/upstream-*.txt` | The CommonMark and GFM texts, and the Pandoc and Obsidian examples, that the upstream spec tests run. |
| Design and implementation decisions | `docs/architecture/` and `docs/plans/` | Explain implementation invariants and historical decisions. |

Wiki examples use ordinary fenced Markdown followed by a prose result. Full
expected dumps live in executable fixtures, avoiding a second, stale dump corpus
inside reader documentation. Changing prose must preserve the stated semantics;
a language change updates its specification and executable evidence together.

Correctness fixtures use the CommonMark-style 32-backtick example format:
source, a line containing `.`, and the canonical expected dump. Fence tags
classify inputs; they never turn syntax on or off. Only an explicit `disabled`
fixture marker affects execution. The Rust fixture suite
(`packages/markdown-core-rs/tests/fixtures.rs`) parses each case and compares
the dump's exact bytes.

## Upstream specifications

The written specifications decide the language: the dialect modules first, then
the CommonMark specification text, the GFM specification for its extensions,
and the Obsidian and Pandoc documentation for the constructs the dialect takes
from them. Where an upstream document is silent or ambiguous, the dialect
module states the rule and an example pins it. A reference implementation's
output is evidence to review, never a gate that decides a case by agreement.

The CommonMark and GFM texts are vendored under `specs/upstream` and their
examples run as the upstream spec tests (`tests/upstream.rs` in the Rust
crate): each example's parse, rendered to HTML as the reference renderers
render it, must equal the example's HTML. An example the dialect reads
otherwise is named in the dialect rule that reads it, as "CommonMark example
N" or "GFM example N"; a difference no rule names fails, and so does a named
example that no longer differs. The Pandoc User's Guide and the Obsidian Help
publish no expected output; their examples, and examples completed from their
prose, are the fixtures `upstream-pandoc.txt` and `upstream-obsidian.txt`,
whose notes cite the source and name the dialect rule where the dialect reads
an example otherwise.

## Reviewing a language change

1. Update the owning syntax page with normal usage, parsed results, and boundary
   behavior. Cross-syntax precedence belongs in the compatibility page and the
   affected syntax rules, not a new implementation-stage checklist.
2. Add or update package fixtures for successful, malformed, empty, escaped,
   nested, and interacting forms. Verify original-source scopes, not just node
   names. Preserve definitions, duplicate values, and empty states as required
   by the contract.
3. Add shared canonical cases for new kinds, fields, enum values, and nullable
   states. Update the JSON inventory, prose, dump grammar, and every binding
   together. The shared manifest is the sole cross-platform case list. A new
   kind takes the next `ordinal` in the JSON inventory; `pnpm generate:node-kinds` then
   regenerates every kind enumeration, and the bindings' compilers point at
   each hand-written consumer that still lacks the kind.
4. Test failure and resource invariants: allocation failures publish no partial
   result, deep traversal is stack-safe, and repeated malformed candidates do
   not cause unbounded rescanning or expansion. A size-doubling case parses
   the same construction at n and 2n bytes and checks expected AST structure
   and a bounded output/source byte ratio; timing alone is not proof.
5. Write a departure from an upstream specification into the owning dialect
   module as a rule with an example. Run the correctness tests and
   conformance targets.

Important compositions include bracket precedence, literal-body ownership,
task prefixes before the first block, attributes on references and their definitions,
heading resolution independent of source order, and table row
geometry. Maintain semantic coverage rather than a percentage
of executed branches or a duplicate documentation-only fixture registry.

## Checks for documentation work

Parse newly written examples with the parser's CLI
(`cargo run --bin markdown-core FILE`) and compare their output with
the prose. Check links and rendered code fences, especially nested code examples,
escaped table pipes, and literal backslashes. Run the AST projection and fixture
audits when touching contract prose. Preserve historical executable cases even
when their full dumps are removed from reader pages.

Run tracked-file audits again after adding new files to the index. Run the
repository's clean-checkout audit after committing and before pushing. See
[testing](testing.md) for platform checks and [releasing](../releasing.md) for
release acceptance.
