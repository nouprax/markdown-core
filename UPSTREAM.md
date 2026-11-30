# Upstream lineage and product boundary

## Rust core lineage

The Rust core under `packages/markdown-core-rs` starts from markdown-rs
(<https://github.com/wooorm/markdown-rs>, MIT), a Rust port of micromark by
micromark's author. The exact baseline is tag `1.0.0`, commit
`1506572f9b406431402928f3a8b3df0b4ae2d8f5` (committed on 2025-04-23),
imported verbatim without upstream history or tags.

The Rust core continues from that base as an independent implementation and
does not track upstream. Its rewrite removes the configuration switches, MDX,
and the HTML and mdast outputs; gives each construct its own typed state in
place of the shared tokenizer state; produces the canonical AST; and adds the
repository dialect. It is the only parser: the Swift, Kotlin and ES bindings
decode the one MCB4 message it produces
([wire format](docs/architecture/wire-format.md)).

## Language authority

Where implementations disagree, the written specifications decide, in this
order: the repository dialect modules under `docs/specs/dialect/`, then the
CommonMark specification text, the GFM specification for its extensions, and
the Obsidian and Pandoc documentation for the constructs the dialect takes
from them. A reference implementation's behavior is evidence, never the rule.

## Earlier C engine

Releases before 3.0 shipped a C engine derived from cmark and cmark-gfm, by way
of the fork at <https://github.com/DongyuZhao/cmark-gfm> (commit
`711032b2a16cf25c3df75033833eba086b17ca6a`). Its CommonMark layer followed
cmark `0.31.2`; its YAML reader followed libyaml at commit
`90a56d4500aa1a1798514c5cb55c3ad4cb095f94`. The C engine was removed in 3.0;
its shared fixtures moved to `specs/fixtures` and remain the conformance
contract every binding runs.

Original copyright, attribution, and license notices remain in `LICENSE` and
`COPYING`. They apply to inherited code and data as described in those files.
New work must preserve every applicable inherited notice.

Archived documents under `docs/deprecated/` are historical evidence only.
