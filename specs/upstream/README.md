# Upstream specifications

The specification texts the dialect builds on, copied verbatim. Their
examples are the upstream spec tests: `packages/markdown-core-rs/tests/upstream.rs`
renders each example's parse to HTML the way the specification's reference
renderer does and compares it with the example's HTML.

| File | Source | SHA-256 |
| --- | --- | --- |
| `commonmark/spec.txt` | CommonMark Spec 0.31.2, [`commonmark/commonmark-spec` tag `0.31.2`](https://github.com/commonmark/commonmark-spec/blob/0.31.2/spec.txt) | `257c41ad946f7a1414a499aca402a1aa8fdac3678532266611348c1cf54f4b80` |
| `gfm/spec.txt` | GitHub Flavored Markdown Spec 0.29-gfm, [`github/cmark-gfm` `test/spec.txt`](https://github.com/github/cmark-gfm/blob/master/test/spec.txt), fetched 2026-11-30 | `7d8e5814befec287ac116786d81ff14e0adc9b13295b4494649e995408fd871c` |

Both texts are by John MacFarlane (the GFM text with GitHub's extensions)
and are licensed under [CC-BY-SA 4.0](https://creativecommons.org/licenses/by-sa/4.0/).
They are unmodified here.

The CommonMark suite runs every CommonMark example. The GFM text repeats
those examples, so its suite runs only the examples of its extensions
(tables, strikethrough, task list items, extended autolinks and the tag
filter), numbered as the GFM text numbers them.

The dialect extends CommonMark, so some examples read otherwise here. Each
such example is named by the dialect rule that reads it otherwise, as
"CommonMark example N" or "GFM example N" in `docs/specs/dialect/*.md`. The
test fails on a difference no rule names and on a named example that no
longer differs.

## Pandoc and Obsidian

The Pandoc User's Guide and the Obsidian Help give examples without expected
output, so their spec tests are fixtures:
[`upstream-pandoc.txt`](../fixtures/upstream-pandoc.txt) holds the guide's
examples for the extensions the dialect takes from Pandoc, and
[`upstream-obsidian.txt`](../fixtures/upstream-obsidian.txt) the Help's
Markdown examples. Each input is copied verbatim from the pinned document
(Pandoc 3.11 `MANUAL.txt`, blob `79568ea93fd6ff8e95203ca89527a7ede008dbb3`;
`obsidianmd/obsidian-help` commit `dfcde45808a911f65e64de4337eb9d479a8d51bc`)
or completed from a rule its prose states, and each note cites its source.
Every binding runs them with the other fixtures. The documents are not copied
here.

## CJK-friendly specification

[`upstream-cjk-friendly.txt`](../fixtures/upstream-cjk-friendly.txt) holds
test inputs of the
[CJK-friendly specification](https://github.com/tats-u/markdown-cjk-friendly)
(MIT), each copied verbatim from its `testcases` files as fetched on
2026-12-03. That specification keeps its expected output as test snapshots,
which are not copied here; each expected dump is the dialect's reading under
`LooseFlanks`, and the file's header names the examples that specification
keeps literal.
