# Emphasis

[Syntax guide](../dialect.md) · [Documentation](../README.md)

Wrap text in one asterisk or underscore for emphasis, or two for strong emphasis.

```markdown
*italic* and _also italic_

**bold** and __also bold__

***both***
```

The first paragraph contains `Emphasis` nodes, the second contains `Strong`
nodes, and the third nests the two kinds. The AST records formatting intent;
a renderer typically displays these as italic and bold text.

## Nest formatting

```markdown
**Read the *important* part** and *visit [the guide](/guide)*.
```

Strong content contains nested emphasis. The later emphasis contains a link.
Matching delimiters belong to the containing node's scope, while its children
cover their own content.

## Spaces and word boundaries

Whitespace alone decides whether a delimiter run can open or close. A run can
open when the character after it is not [Unicode
whitespace](../dialect.md#whitespace), and can close when the character before
it is not. The start and the end of the text count as whitespace.

```markdown
The * spaced * pair stays literal.

word*inside*word and word_inside_word
```

The spaced pair remains text. Asterisks can emphasize `inside` within a word;
underscores in the second spelling stay literal, because an underscore run
that could both open and close opens only after punctuation and closes only
before punctuation (CommonMark's word rule for `_`, unchanged). Ambiguous runs
follow CommonMark's delimiter matching, including its rule of three for runs
that could both open and close.

## Delimiters next to punctuation

CommonMark adds a punctuation clause to the rule above: a run followed by
punctuation opens only when it is preceded by whitespace or punctuation, and a
run preceded by punctuation closes only when it is followed by whitespace or
punctuation. That clause keeps the closing run literal whenever the emphasized
text ends in punctuation and a letter or an ideograph follows directly, in any
script:

```markdown
**Note:**text, **"quoted"**word, **Warning!**Do this

这是**“引号”**文字，**加粗。**然后，**（括号）**后
```

Markdown Core does not apply the punctuation clause: each of the six runs
above is strong. The same rule holds for every delimiter family that pairs by
flanking: `*`, `_`, [`~~`](strikethrough.md), [`~` and
`^`](superscript-and-subscript.md), [`==`](marks.md) and [`++`](insertion.md).

Because of this, CommonMark examples 352, 354, 368, 369, 380 and 392 read
otherwise. In five of them a run between punctuation and a letter now pairs:
`a*"foo"*` and `a**"foo"**` are emphasis and strong, `*$*alpha.` emphasizes
`$`, and `*(*foo)` and `**(**foo)` emphasize `(`. In the sixth, `*(*foo*)*`,
CommonMark nests one emphasis inside another, and Markdown Core pairs the
first two runs and the last two: `(` and `)` are each emphasized and `foo` is
not. To nest the same kind of emphasis directly against punctuation, write the
inner level with the other sign: `*(_foo_)*`.

A document written this way renders the affected runs literally in a strict
CommonMark renderer. The strict rule is the `LooseFlanks` feature turned off,
which the CommonMark profile does.

Escaped signs and signs inside [code](code.md) do not participate. An unmatched
run stays text. Formatting can span a soft line break inside one paragraph,
but cannot continue across a block boundary.
