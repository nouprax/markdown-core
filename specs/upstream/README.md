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
