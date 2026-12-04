# Feature fixtures

What the dialect reads with a feature on and with it off
(`docs/architecture/editor-integration.md` §6.4, A8.2). Each feature of
`docs/specs/features.json` has one file here, named after it (`TaskList` is
`task-list.txt`).

A file uses the example format of `specs/fixtures`: Markdown input, a `.`
separator, and the reviewed canonical AST dump. Unlike those fixtures, which
are read with the core profile alone, the words after `example` on the fence
choose the profile the example is read with: a base, `core` or `commonmark`,
then each feature turned on (`+Name`) or off (`-Name`), in the order of the
features' codes.

Each input of a feature's file is written four times, in this turn:

1. `core`: every feature on.
2. `core -Feature`: the core profile less the feature, and less each feature
   that requires it (`Spans` goes with `Attributes`). The feature's markers are
   text, or what another feature makes of them.
3. `commonmark +Feature`: CommonMark and the feature alone, with each feature
   it requires.
4. `commonmark`: CommonMark alone.

So each file states two pairs of the feature on and off: among every other
feature, and with none. At least three inputs of a file read otherwise on and
off in one of the pairs; the others are controls, which state what the
feature leaves alone.

`packages/markdown-core-rs/tests/profiles.rs` reads every file and holds its
shape: the four readings of each input, in turn, and no file that is no
feature's. `RENEW_PROFILES=1 cargo test --test profiles features_on_and_off`
writes the dumps as the parser reads them now; every dump change is reviewed
with the change that caused it.

A tab in an input is written `→` (U+2192).
