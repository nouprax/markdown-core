# Incremental parsing: difference ledger

Every place where the result, a target or an oracle differs from what it
was, with its reason and its approval. Base: revision `120ddeb`.

| Id | What | Before | After | Reason | Approval | Evidence |
| --- | --- | --- | --- | --- | --- | --- |
| L1 | E05 `hostFragments`, first fragment | `[3, 5]` | `[2, 4]` | arithmetic error in the hand-written target: in `> *a\n> c*` the paragraph's first line `*a` is bytes 2..4 (its dump: `Paragraph scope=1:3..`, column 3 is byte 2), as `nodeAt` 7 → `Text 7..8` of the same case | the user, decision card in the project thread, 2026-11-30 | `tests/incremental_cases.rs` e05 |
| L2 | A shortcut reference followed by `[` whose closing `]` is only found after a blank line | `[id][: /y` … blank line … `]`: not a link (the scan for a following label crossed the blank line, into the next segment) | a link (the label scan stops at a blank line, which ends the text the label would be in) | the scan read bytes of another paragraph, so a paragraph's parse depended on text past its end; CommonMark 6.3: a link label is inline content of one paragraph | engineering fix, no grammar added; 0 of 4199 fixtures change | trail seed 1089 step 295; `tests/fixtures.rs`; the oracle shares the construct and changed with it |
| L3 | Bytes recorded as read by block look-ahead helpers | not recorded | recorded (inventory §2) | a piece must be replayed when a byte it looked at changes | no output change | trail seed 8 step 89; fixtures |

No other output differs: `tests/incremental_equivalence.rs` (oracle ↔
`parse` ↔ open on every fixture example) and `examples/differential.rs`
(0 of 100 000 random documents differ) hold at the head of the branch.
