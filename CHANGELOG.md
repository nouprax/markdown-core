# Changelog

All notable release changes are recorded here. Markdown Core follows Semantic
Versioning for source packages and public API behavior.

## 3.0.0 - unreleased

- A language server, `packages/markdown-core-lsp` (`markdown-core-lsp` over
  stdio, LSP 3.17), built only from the public Rust session: incremental
  `didChange`, semantic tokens (full, delta, range), diagnostics, document
  symbols, folding ranges, document links, hover, definition and references
  of link references, highlights and linked editing of paired delimiters, and
  dialect profiles from the client's settings
  (`docs/architecture/language-server.md`). `TileDelta::touched` now holds
  every part of a tile that reads otherwise, so each part outside it reads as
  it did.

- One Rust parser (`packages/markdown-core-rs`) replaces the C engine. Swift,
  Kotlin and ES decode the one message it produces; the C library, its CMake
  package, CLI, header and pkg-config files are no longer published. Each node
  has one `span` (absolute UTF-8 byte offsets) in place of `extent` and
  `runs`, and `scope(of:in:)` answers one scope. Parsing has no depth limit on
  any platform.

- Only the whole-document parse remains. The incremental session is removed
  from C and all three bindings, with its streaming steps (new, append,
  flush), its edits and its error codes (`SESSION_FLUSHED`,
  `SESSION_STREAMING`); so are the language engine and its Swift
  `MarkdownCoreLSP` product, Kotlin `lsp` package and ES `./lsp` entry point,
  the context queries (locate, context, spell), the field and marker
  queries, slot kinds and cues, and `Metadata.fields`. Parsing, the AST
  accessors, the dump, the definition tables and the scope, path and
  hit-test queries are unchanged. The incremental correctness set, the
  stream and completion benchmarks and their CI jobs go with them.

- Parse fixes found by the random differential against the Rust parser: a
  callout right after a reference definition has its title; a backslash
  formula opener with no closer, `\\(` or `\\[`, is escaped as written (`\(`);
  an address in a Text whose trailing spaces are trimmed before a line ending
  is placed on its own bytes, and the Text after it keeps that whitespace in
  its scope; a bare URL no longer takes a citation key's letters as its scheme
  (`@http://e`); an unclosed block whose empty last line is in a block
  quote ends after that line's prefix, in one run per line; and a link
  destination with a parenthesis left open is no destination, as CommonMark
  6.3 has it (`[](( "")` is text); and a closer of `*` or `_` that can also
  open no longer bounds the opener search of one that only closes, as in
  cmark 0.31 (`**d*n*r*` is `*<em>d<em>n</em>r</em>`).

- Ordered list markers are decimal only, `1.` or `1)`: Pandoc's letters,
  Roman numerals, `#.` and both-sided `(1)` markers are ordinary text, and a
  list nested in an item may start at any number, as in CommonMark. The
  list's `variant` is removed in C (`markdown_core_ordered_list_variant`),
  Swift, Kotlin and ES (`OrderedListVariant`) and the dump; the delimiter is
  a plain enum, `period` or `parenthesis`, and
  `markdown_core_node_list_properties` no longer takes a variant.

- Pandoc's numbered examples are removed: `(@label)` and `(@)` are ordinary
  list text and a bare `@label` is always a bibliography citation. The
  `Specimen` kind, the `specimen` slot, the specimen citation referent and
  the document's specimen table are gone from C
  (`markdown_core_document_specimen_*`, `markdown_core_specimen_*`),
  Swift, Kotlin, ES, the wire format and the dump.

- Pandoc's nameless fenced divs are removed: every container directive is
  named, `:::name`, and a line such as `::: {.warning}` or `::: note`, with
  a space after the colons, is paragraph text. `DirectiveBlock.name` is
  never null: C's `markdown_core_node_directive_properties` writes a
  `markdown_core_string`, Swift and Kotlin expose `name: String`, ES
  `name: string`, the wire format writes a plain string and the dump never
  writes `name=null`.

- Pandoc's implicit heading references are removed: a heading declares no
  reference label, so `[Heading]`, `[Heading][]` and `[text][Heading]` are
  bracket text unless a link reference definition declares the label; link
  to a heading by its anchor, `[text](#heading)`. The document's label
  table lists `Reference` nodes only: C's
  `markdown_core_document_reference_for` never returns a `Heading`, and
  Swift's `reference(for:)`, Kotlin's `reference(label)` and ES's
  `reference(label)` return a `Reference`.

- Automatic heading anchors are removed: a heading's `anchor` is the
  explicit one its attributes declare, `# Title {#title}`, and null without
  one; the parser derives no anchor from a heading's text and reserves no
  name for one. `markdown_core_node_anchor` and
  `markdown_core_attribute_value_anchor` return the
  `markdown_core_optional_string` itself and cannot fail. Swift, Kotlin and
  ES `anchor`, the wire format and the dump carry only explicit anchors.

- Callouts, cross links and cross embeds take attributes. A callout's
  attribute block ends its marker line, after the title and the spaces
  before it, `> [!note] Title {#id .c}`, and is the `Callout`'s; a title
  that was only the block is null. A cross link's or an embed's follows its
  closing brackets right away, `[[Note]]{.c}`, `![[clip.mp4|320]]{autoplay}`,
  as a link's or an image's does.

- A definition starts only with `:`; Pandoc's `~` marker is text. A lone
  `-` in an attribute container is an ordinary bare name, `{-}` giving the
  record `-="true"`, no longer the class `unnumbered`.

- Task checks accept only `[ ]`, `[x]` and `[X]`, `[?]` and `[-]`; any
  other character between the brackets is ordinary text. A list item's
  authored `marker` string is replaced by a `status`: open, done, question
  or cancelled, and null for an ordinary item. C reads it with
  `markdown_core_node_list_item_status` (`markdown_core_task_status`), which
  replaces `markdown_core_node_list_item_marker`; Swift, Kotlin and ES expose
  `status` (`TaskStatus`), replacing `marker`, `tasked` and `completed`; the
  dump writes `status=done`.

- Rename the image node `Embedded` to `Embed` and the workspace transclusion
  `CrossEmbedded` to `CrossEmbed` across C, Swift, Kotlin, ES, the dump and
  the fixtures: C uses `MARKDOWN_CORE_KIND_EMBED` and
  `MARKDOWN_CORE_KIND_CROSS_EMBED`, ES uses `kind: "embed"` and
  `"crossEmbed"`, and the visitors' callbacks are `embed` and `crossEmbed`.
  A formula's `embedded` placement is unchanged.

- Android requires API 24 (Android 7.0) or later, up from API 21, matching
  the Google Play services and AndroidX floor; CI tests it on an API 24
  emulator. The build moves to AGP 9.5.2.

- Lend one line of a flushed session: `markdown_core_session_lines` counts
  the text's lines, the empty one after a last line ending included, and
  `markdown_core_session_line(session, line, &text)` lends line `line`,
  counted from 1, without its ending, in constant time
  (`MARKDOWN_CORE_SESSION_STREAMING` before the flush,
  `MARKDOWN_CORE_OUT_OF_BOUNDS` for a line the text does not have). The
  language engine places a protocol position on that one line instead of
  counting line endings from the text's start, so a didChange or a
  completion no longer costs more the further down the document it is.

- Bind the language engine in Swift, Kotlin and ECMAScript (LSP plan, step
  4b): the Swift product `MarkdownCoreLSP`, Kotlin's package
  `com.nouprax.markdown.core.lsp` and the ECMAScript entry point
  `@nouprax/es-markdown-core/lsp` each have a `Server` with one method per
  protocol method the C engine serves (`initialize`, `shutdown`, `open`,
  `update`, `close`, `complete`) and its `phase`, the protocol's `Position`,
  `Scope` and `Edit` (a content change, whose missing scope is the whole
  text), `Capabilities`, `Completions`, and an error whose code is the
  protocol's (Swift `ServerError`, Kotlin `ServerException`, ECMAScript
  `ServerError`). Each binding calls `markdown-core-lsp` directly, through
  the target that already builds the parser: SwiftPM builds it from source,
  Kotlin links it into its JNI library and cinterop, and the WebAssembly
  module exports it. Each binding's tests replay `specs/lsp/transcripts` in
  process and must give the JSON-RPC adapter's answers.

- Keep each open document of the language engine as a flushed session
  (incremental edits plan, step E3): `didOpen` parses the text into the
  document's session and flushes it, each change of `didChange` is one edit
  of the session, which reads again only the blocks the edit damaged, and a
  completion request locates the session at its cursor instead of parsing
  the version and asking a fresh context. The server holds no copy of the
  text: it reads the session's through the new
  `markdown_core_session_source`, which lends the text until the session's
  next step. A change whose scope's start is after its end is refused before
  any of its edits applies; an edit that cannot allocate closes the
  document, whose text the server no longer knows. A context query at the
  end of a destination the text's end opens, such as `[a](`, no longer reads
  the byte after the text.

- Edit a flushed session from Swift, Kotlin and ECMAScript (incremental
  edits plan, step E2): `MarkdownSession.edit(from:to:with:)` in Swift and
  `edit(start, end, text)` in Kotlin and ECMAScript replace the text between
  two cursors, given as positions in the session's unit, and return the
  parse of the new text, in which a node the edit did not reach is the old
  node and one it read again keeps the old node's id. An edit before the
  flush throws the new error code `sessionStreaming` (Kotlin
  `SESSION_STREAMING`); an edit whose cursor stands nowhere in the text, or
  whose end is before its start, throws `outOfBounds` and leaves the
  session's context as it was. The wire's `markdown_core_wire_session_edit`
  answers the edit's document as a step's message.

- Stop an edit's re-read where it meets the old reading (incremental edits
  plan, step E1a, stage 2): past the edit, at the start of a line where an
  old top-level block starts on a line of its own, nothing is open and no
  candidate is live, the edit takes the old blocks from there to the end
  back as they were, with their ids, headings, definitions and declarations,
  and `markdown_core_session_reread` reports the re-read ending there. An
  edit that changes the labels declared after its rest point still reads
  the whole text again. Blocks inside a list or other container stop the
  re-read once nested resync lands (step E1b).

- Edit a flushed session (incremental edits plan, step E1a):
  `markdown_core_session_edit(session, start, end, text, length, &document)`
  replaces the text between two cursors, given as positions in the
  session's unit, and answers the parse of the new text. The edit reads the
  text again from a rest point before the damaged top-level block, on the
  parse state the flush kept, so the nodes before that point are the old
  nodes, and the nodes it reads again keep the ids of the old nodes they
  continue. `markdown_core_session_reread` reports the bytes the last edit
  read again. A new status, `MARKDOWN_CORE_SESSION_STREAMING` (5), answers
  an edit before the flush. The re-read goes to the end of the text for
  now; stopping where the new reading meets the old one comes next.

- Rename the session's end of text and its release, ahead of edits
  (incremental edits plan, step E1): `markdown_core_session_finalize` is
  `markdown_core_session_flush`, `markdown_core_session_free` is
  `markdown_core_session_close`, the wire's
  `markdown_core_wire_session_finalize` is `markdown_core_wire_session_flush`,
  and the status `SESSION_FINALIZED` is `SESSION_FLUSHED`. The Swift, Kotlin
  and ECMAScript sessions' `finalize()` is `flush()`, and their error code
  `sessionFinalized` (Kotlin `SESSION_FINALIZED`) is `sessionFlushed`
  (`SESSION_FLUSHED`). A flush keeps the parse state, which the edits will
  read; the close releases it with the rest of the session.

- Start the language engine (language engine plan, step 4a):
  `markdown-core-lsp`, a C library in `packages/markdown-core/lsp`, serves
  the Language Server Protocol's lifecycle, position encoding negotiation
  (UTF-8 when the client offers it, UTF-16 otherwise), and open, incremental
  change and close of documents, and answers completion with an empty list
  after parsing the document's version and asking the parser's context at
  the cursor. `markdown-core-server` serves it as JSON-RPC on stdio, with a
  JSON reader and writer of its own. `specs/lsp/transcripts` records what
  the server answers, and the bindings will replay it. The library is not
  installed yet.

- Ask the context, the path, the fields and the markers of an ECMAScript
  `MarkdownSession` (language engine plan, step 3c), as the Swift and Kotlin
  sessions answer them: `locate(position)`, which updates the session's
  `context`, and `spell(slot, value)`, which spells an `Edit` in a slot of
  it; `path(position)`; `scope(node, field)`, where a field is a `SlotKind` or
  null; and `markers(node)`. `Metadata.fields` and `Slot.cues` export the
  dialect's lexicons. The WebAssembly module exports the wire's query
  answers, and the conformance tests answer the shared corpus
  `specs/context` line for line.

- Ask the context, the path, the fields and the markers of a Kotlin
  `MarkdownSession` (language engine plan, step 3b), as the Swift session
  answers them: `locate(position)`, which updates the session's `context`,
  and `spell(slot, value)`, which spells in a slot of it; `path(position)`;
  `scope(node, field)`; and `markers(node)`. `NodeKind` and `SlotKind` are
  public and generated from the contract, and `Metadata.fields` and
  `Slot.cues` export the dialect's lexicons. The queries cross the MCB3
  wire as answers of their own (`markdown_core_wire_locate`,
  `markdown_core_wire_spell`, `markdown_core_wire_field`,
  `markdown_core_wire_markers` and `markdown_core_wire_dialect`), which the
  ECMAScript binding will read too, and the Kotlin tests answer the shared
  corpus `specs/context` line for line.

- Ask the context, the path, the fields and the markers of a Swift
  `MarkdownSession` (language engine plan, step 3a), which holds the native
  parse of its text, so no query parses it again and none takes the source.
  The context is the session's state at its cursor:
  `MarkdownSession.locate(_:)` moves the cursor and updates
  `MarkdownSession.context`, a `Context` of open blocks, inline openers and
  `Slot`s, in place, an append or the finalize clears it, and
  `spell(_:in:)` spells values in a slot of it, each as a `Slot.Insertion`
  whose caret counts columns in the session's unit. In C,
  `markdown_core_session_locate` updates the context a session keeps and
  `markdown_core_session_context` lends it, so no binding holds or frees a
  context of its own;
  `path(at:)` answers the nodes over a position, `scope(of:field:)` a node's
  fields of a slot kind and `markers(of:)` its markers, for a node of the
  current document or one an append left unchanged. An editor holds a
  finalized session per version of a text. `NodeKind` and `Slot.Kind` are
  generated from the contract. The dialect's lexicons are exported:
  `markdown_core_metadata_field_count` and `markdown_core_metadata_field_at`
  (Swift `Metadata.fields`) name the properties fields, and
  `markdown_core_slot_cues` (Swift `Slot.cues`) the bytes after which a slot
  may begin empty, an editor's completion triggers. `specs/context` holds
  what the C queries answer over the context fixture, asked of a finalized
  session, which the Swift binding must answer too.

- Read properties with a YAML parser that reads as libyaml does (language
  engine plan, step 2e). Each member of the envelope is read by one
  recursive-descent pass in the properties language, with libyaml's
  readings (`elements/yaml.c`), in place of the hand-written decoder; the
  fields, their values and the recovery between members are as before. A
  few readings now follow YAML: a NUL in a value reads as U+FFFD, as in
  the rest of the document, instead of invalidating the member; an item may
  start on the line after its bare `-`; a block list item less indented than
  the first, or a list inside a list item (`- - a`), invalidates the member;
  a `...` line inside a bracketed list that goes on to more lines
  invalidates the member; and a comment line indented less than a literal's
  text ends the literal. The field query gives each member's name a scope
  of slot kind `field` and each of its values one of slot kind `value`. In
  an envelope the context query answers the Metadata block and those
  slots, an open `field` at a line that names no field yet, and the empty
  value after `state: `; `markdown_core_slot_spell` writes a name as it is
  and a value as the scalar it is in holds it, bare when it reads back as
  that text and in double quotes otherwise.

- Ask where a node's fields and markers are (language engine plan, step
  2d). `markdown_core_document_field` returns the source ranges of a node's
  fields of one slot kind, as written: a link's destination without its
  angle brackets, a value without its quotes, a class without its dot. The
  slot kind `none` returns the node's other fields, such as a literal or a
  title. `markdown_core_document_markers` returns the rest of the node's own
  source, its syntax: `**`, `##`, `]]`, list markers, fences. Both are
  computed on request by the scanners that read the fields. The context
  query uses them to confirm a slot, so a block's slot is closed only when
  the document reads the field: `> [!no` without its `]` leaves the
  `variant` slot open, and so does `{.fo` in a fence's info string for the
  `class` slot. A reference definition's fragment that ends the text now
  starts after its `#`. A field with a NUL, which the parse reads as U+FFFD,
  is found where it is written. A quoted attribute value that no quote
  closes ends with its line, so the next line's slot is a new member's,
  and a fence that interrupts the paragraph ends the attribute block. A
  spelling no longer ends a directive's label or a quoted value that an
  earlier line leaves open.

- Write a value into a slot (language engine plan, step 2c).
  `markdown_core_slot_spell` returns the text that replaces a slot's source
  before and after the cursor: the value in the field's own syntax, with
  escapes, `<…>`, braces or quotes where the field cannot hold it bare, the
  shortest closer when the construct is still open, and the caret after the
  value, before the closer. It returns no text for a value the field cannot
  hold there, such as a `]` in a footnote's label, or a byte that would end
  or begin a construct around the slot. The context query no longer offers
  a slot inside an autolink or inside an attribute's value or name, the
  name of a directive that a reference definition's `:` begins, or a
  container directive whose braces follow a space after its name.
  `[^a^b]` with its definition no longer frees the superscript twice.

- Ask what the cursor may be typing (language engine plan, step 2b).
  `markdown_core_document_context` parses the source before a position and
  reads what that parse leaves open: the open blocks, the inline openers,
  and the slots, each with its slot kind, its owner kind, the field's source
  before and after the cursor, the earlier fields it depends on, such as
  `Note` in `[[Note#`, and whether the whole document finishes its
  construct. The whole document confirms every opener and slot, so nothing
  inside a code span, a formula or another construct that absorbs it is
  offered. `markdown_core_document_path` returns the nodes that hold a
  position, the root first. The context covers every slot kind but
  `Metadata`'s fields, which come with the reworked YAML parser.

- Name the slots an editor completes (language engine plan, step 2a). The
  canonical AST contract lists fourteen slot kinds, the roles of the fields
  whose source holds a name, a key or a path: `dest`, `anchor`, `label`,
  `footnote`, `bib`, `specimen`, `name`, `id`, `class`, `record`, `variant`,
  `info`, `field` and `value`. Each field names the slot kinds its source
  writes. The C facade adds `markdown_core_slot_kind`, numbered by the
  contract's ordinals, and `markdown_core_slot_kind_name`.

- Add topics: `#` followed by a name, as on social platforms, is an inline
  `Topic` leaf whose `name` excludes the `#`. A name is runs of Unicode
  letters, combining marks, emoji, digits, `_`, `-` and twitter-text's hashtag
  joiners, joined by single `/` signs, with at least one character that is
  neither a digit nor a joiner. A `#` opens a topic at the start of an inline
  container or where twitter-text's hashtag boundary allows; a name followed
  at once by `#` or `://` is not a topic. Heading anchors include `#name`. The
  C facade adds `markdown_core_topic_name`, MCB3 writes the name, and the
  bindings add `Topic`. See [Topics](docs/specs/dialect/topics.md).

- Read a node's children, and every node-valued field, as a sequence
  (incremental parsing, step 6). The C facade's `markdown_core_nodes`, a
  borrowed `items` array and its `count`, replaces the sibling chain:
  `markdown_core_node_children` returns a node's children, and
  `markdown_core_node_callout_title`, `markdown_core_node_definition_term`,
  `markdown_core_node_cite_citations`, `markdown_core_citation_prefix`,
  `markdown_core_citation_suffix`, `markdown_core_footnote_content` and
  `markdown_core_specimen_content` write one. A definition's bodies are
  `markdown_core_node_definition_body_count` and
  `markdown_core_node_definition_body_at`. `markdown_core_node_get_first_child`,
  `markdown_core_node_get_next_sibling`, `markdown_core_node_child_count`,
  `markdown_core_node_definition_bodies`, `markdown_core_definition_body_next`
  and `markdown_core_definition_body_content` are removed. A `Cite`'s
  children are empty, as the canonical AST states: its items are its
  `citations`. The bindings and MCB3 are unchanged.

- Give every extent one rule: it is a byte offset in the input of the parser
  that produced the node. Block extents stay source offsets; an inline
  node's extent is now an offset in its inline root's content, which starts
  at 0. A table's head, content and foot rows are one relation. Every
  `Markup` gains `runs: [Run]` after `extent`, part of equality. A
  `Run(lead, span)` is a stretch of the node's own source: the first
  measured from the end of the previous node's source in the same relation,
  or from the start of its owner's, and each other from the end of the run
  before. Every node has at least one run. Between its first and last run,
  the runs cover exactly the node's own source; the bytes between them
  belong to its containers. `document.scope(of:in:)` returns `[Scope]`, one
  per run in source order, read from the node's own runs. `node(at:in:)` and
  the dumps read every range (`scope=` joins them with `,`). The C facade
  adds `markdown_core_node_runs` and `markdown_core_scopes_free`, and
  `markdown_core_document_scope` writes an array and its count. MCB3 writes
  each record's runs after its extent.

- Keep a paragraph whose only content is one standalone formula a
  `Paragraph` that holds that `Formula`, as micromark-math does: `$$x$$`
  alone on a line no longer becomes a `FormulaBlock`. Only the block forms
  make one: `$$` or `\\[` fences on lines of their own, and a fenced code
  block whose info string is `formula`.

- Make each link reference definition a `Reference(label, dest, title)`
  leaf block where it was written, with the anchor and attributes the
  definition states; a paragraph of only definitions is its References.
  A reference `Link` or `Embedded` now holds `dest: .reference(label)`, the
  normalized label it names, no title and only its own anchor and
  attributes: definition attributes are no longer merged into occurrences.
  `document.references` lists the definitions in source order and
  `document.reference(for:)` resolves a label to the first `Reference` that
  states it or, when none does, the first `Heading` whose text declares it.
  A `Reference`'s explicit anchor reserves its name, so a heading that would
  compute the same anchor takes the next suffix. The C facade replaces
  `markdown_core_node_primary_attributes`,
  `markdown_core_node_inherited_attributes` and `markdown_core_node_resource`
  with `markdown_core_node_attributes`, and adds
  `markdown_core_document_reference_count`, `_at`, `_for`,
  `_reference_label_count`, `_reference_label_at` and
  `markdown_core_reference_label`. MCB3 drops resource ordinals, writes a
  `Link`'s and `Embedded`'s `dest` and `title` directly, and appends the
  Reference table and the reference label table to the definition tables.

- Give every public call one error model. A C call that can fail returns a
  `markdown_core_status` -- `MARKDOWN_CORE_OK`, `ALLOCATION_FAILED`,
  `OUT_OF_BOUNDS` or `KIND_MISMATCH` -- and writes its result through
  out-parameters only on success; the heap `markdown_core_error`, its message
  and `markdown_core_error_code` are removed. Each call checks its arguments
  once, where they enter: a kind accessor refuses another kind, an `*_at`
  refuses an index at or past its count, `markdown_core_node_kind_name`
  refuses a value outside the enum, a scope or dump refuses a source that
  ends before its node, and `markdown_core_document_node_at` refuses a line
  or column below 1 and answers a `NULL` node as a result. A source over
  1 GiB is `ALLOCATION_FAILED`. An MCB3 failure message carries the status
  code and no message string. Swift replaces `ParseError` with
  `MarkdownCoreError` and its `ErrorCode`, and `scope(of:in:)`,
  `node(at:in:)` and both dumps now throw `.outOfBounds` on the same
  conditions.

- Give every node an id and a raw extent, and compute scopes on request
  (incremental parsing, step 1). `Markup` loses `scope` and gains `id:
  MarkupID`, numbered from 1 in canonical walk order, and `extent: Extent`,
  its signed `lead` from the previous node in the same relation (or its
  owner's start) and its `span`, in bytes of UTF-8 source. Equality is deep
  and includes ids, and hashing reads the id. `Document.parse` takes a text
  unit, UTF-16 by default in the bindings (C adds
  `markdown_core_document_parse_in`; `markdown_core_document_parse` counts
  UTF-8), and
  `document.scope(of:in:)` and `document.node(at:in:)` compute positions in
  that unit from the extents and the source; the dump takes the source too.
  Scopes follow one byte rule, so `SoftBreak`, `LineBreak` and a `Citation`
  that end on a line terminator now end at `L:0`, a zero-byte document is
  `1:1..1:0`, and a grid or multiline cell that ends on a blank line part
  ends at its last byte. Footnote and specimen definitions stay where they
  are written: `Document.footnotes` and `Document.specimens` are lookups in
  source order with `footnote(for:)` and `specimen(for:)`, `Footnote.id` and
  `Specimen.id` become `label`, and an inline note is a `Footnote` with a
  null label owned by its `Citation` through the `footnote(note)` referent,
  with no generated `inline-N` id. The wire format becomes MCB3, and Swift
  holds one immutable record per node again, released without recursion.

- Add sessions (incremental parsing, step 2). A session holds a text and the
  document parsed from it: `MarkdownSession` in Swift, Kotlin (`AutoCloseable`)
  and ECMAScript (`dispose()`), and `markdown_core_session_new`, `_append`,
  `_document`, `_text` and `_free` in C. `append` adds text at the end, stored
  as given, so a scalar may be split between two appends. Each append parses
  the whole text again and publishes a document that continues the previous
  one: a node that continues an old node keeps its id, and a node whose value
  is unchanged is the old node, equal to its predecessor. `Document.parse` is
  a session that reads its source once. MCB3 gains the session entry points
  `markdown_core_wire_session_new` and `_append`.

- Keep a tab in a pipe table's header cell after a leading caption, as every
  other pipe cell does. That one header was filled the way a simple table's
  cells are, column by column, so each tab became the spaces it reached:
  `Table: cap`, a blank line and ``| `a→b` | c |`` over `| - | - |`, with
  `→` a tab, gave the code `"a    b"` where the same header without the
  caption gives `"a\tb"`.

- Take the line after a callout's marker line lazily exactly when a
  paragraph would take it. Indented code, an HTML block of the seventh kind,
  a dash-led table and a definition list's term do not open on a lazy line
  after a paragraph, but they did after a marker line, so the line left the
  callout: `> [!note]`, `term`, a blank line and `: def` gave an empty
  callout and a top-level definition list whose term was `term`, and
  `> [!note]` over `    code` gave an empty callout and a top-level code
  block. As after `> quote`, the line now starts the callout's body; a list,
  heading, fence or grid table still ends the callout.

- Read a table the same wherever its indentation comes from, but for the tab
  stops a tab after it reaches. Indenting a simple or multiline table by one
  to three spaces made its first column right- or center-aligned: alignment
  was measured from the container's content, where the indentation is,
  instead of from the column's own dash run, so the result depended on
  whether the same indentation came from spaces or a list item. Tab stops
  were counted from the container's content rather than the line, so a tab
  after `- x` or one a `>` prefix consumed in part moved the columns
  differently from Pandoc and from one line to the next. Simple, multiline
  and grid tables and their rows now begin at the table's margin, the
  indentation all of its lines share, and pipe rows at their own first
  non-space byte; they began at the container's content, on indentation or on
  a tab the prefix shared, so `   | c | d |` under an indented header started
  at column 1. A grid line with text before its left border no longer joins
  the grid, which dropped that text.

- End a block in a grid or multiline table's cell that a blank line of the
  cell closes at column 0 of that line, as an empty line does at the top
  level. It ended on the row's last byte or on the next cell's text, outside
  its cell: a list in the first cell of `| - item | x   |`, closed by the
  row's blank line below it, ended at `3:16`, the table's right border,
  instead of `3:0`. A footnote defined in a cell, a list item, and indented
  code did the same.

- Parse a lazy line's text as the same text parses with the quote's prefix.
  A lazy line kept its indentation in the content of the paragraph it went to.
  After a callout's marker line, where it opens the body's first paragraph,
  `> [!note]` followed by `   lazy` gave the paragraph `2:1..2:7` and the
  text `"   lazy"`, where they are `2:4..2:7` and `"lazy"`. Everything that
  read that content saw the indentation too: an indented reference
  definition did not define, a lone `$$x$$` stayed inline, a pipe row's
  indentation decided whether a table formed and gave it an empty first
  cell, a setext heading's anchor gained leading hyphens, and a line led by a
  link, code or emphasis began with a text node holding only the
  indentation. A lazy line that continued a paragraph did the same once a
  reference definition before it was taken: `> [a]: /x`, `   bar`, `> ===`
  gave the heading `2:1..3:5` with the anchor `---bar`, where it is
  `2:4..3:5` and `bar`.

- Report a directive's label, and an inline directive's end, where the user
  sees those bytes in the editor. A block directive's label added the fence's
  column to a position already counted from the start of the line, so after
  indentation or a container prefix it, and everything in it, lay to the
  right of its brackets: `> :::note[a]` gave the label `1:12..1:14` on a
  12-byte line, where it is `1:10..1:12`. In a grid or multiline table cell
  it was counted from the cell's content instead of the line. An inline
  directive and its label ended one column before the byte after them, which
  at a table cell's edge is the end of the row, so they ran into the next
  cell or onto the table's border.

- Stop the walk back from a delimiter run to the character before it at a
  `~` that a continuation byte follows, which UTF-8 never has. The walk
  stepped over continuation bytes and `~` alike, so bytes that are not UTF-8,
  with stray continuation bytes between `~~` runs, took time quadratic in the
  length of the paragraph: 120 KB of them took seconds. Valid UTF-8 parses
  exactly as before.

- Decode UTF-8 without validating it. Valid UTF-8 is the caller's
  precondition, and on it every result is unchanged: checking each character
  for overlong forms, surrogates and continuation bytes never failed there,
  and it cost every character outside ASCII. Pipe-table cells are scanned as
  bytes for the same reason. Input that is not valid UTF-8, which no binding
  produces and only raw-byte entry points (the C API, the command-line tool
  and the ES package's WebAssembly export) accept, parses to an unspecified
  result; the parser still reads only the bytes it is given and terminates.
  Headings, reference labels, citation keys, emphasis, extended autolinks and
  pipe tables in non-ASCII text cost less at every width. In ASCII text,
  digits in citation keys and specimen labels, and `-`, `;`, `@` and `w` in
  inline text, cost one to three instructions more each.

- Apply the rule that an extended autolink's last two domain segments hold
  no underscore after non-ASCII characters too: `www.例_b.c` and
  `https://例_b.c` are no longer links. The domain is walked a character at a
  time; it used to end at the second byte of the first multi-byte character.

- Give whitespace fixed, named classes, following the text of CommonMark
  0.31.2 (`docs/specs/dialect.md`). Whitespace is a space, a tab or a line
  ending everywhere except delimiter flanking, which keeps Unicode whitespace.
  Vertical tab and form feed no longer separate link parts, HTML attributes,
  table cells or task prefixes, or follow list and HTML-block openers. An
  unbracketed link destination and an absolute URI exclude every ASCII control
  character, DEL included; a pointy destination keeps the spaces it encloses;
  an info string is trimmed before its references are decoded. A non-breaking
  or other non-ASCII space no longer ends a superscript or subscript, is not
  trimmed from citation affixes, may appear in a braced citation key, and does
  not end a `www.` domain. Register the differences from cmark, cmark-gfm and
  Pandoc; micromark agrees with the specification's text on every cmark one.

- Classify characters for syntax with Unicode 17, as the dialect specifies:
  whitespace, punctuation, symbols, letters and numbers now come from one
  generated table, where punctuation and symbols came from older tables.
  169 characters added to P since those tables are now punctuation, 861
  added to P or S now count as CommonMark punctuation for emphasis flanking,
  and U+166D, which Unicode moved from P to S, is no longer punctuation for
  autolink host names and table captions. Classifying a character is one
  load for U+0000..U+00FF and two for any other character, whatever its
  script.

- Split a `class=` attribute value where HTML splits a `class` attribute: at
  tab, line feed, form feed, carriage return and space. Vertical tab and
  non-ASCII spaces, written or from a character reference, now stay inside a
  class instead of separating classes as Unicode Zs did. The split reads bytes
  and decodes no UTF-8. Pin the deliberate difference from Pandoc, which splits
  at every Unicode space.

- Treat `Citation`, `Footnote`, `Specimen`, and `Metadata` as Markup nodes in
  every binding, reached through their named owning relations. One `MarkupVisitor`
  provides enter/exit callbacks across all 43 kinds,
  with `MarkupVisitPhase` naming the visit phase. The walker is the sole
  traversal engine; remove public single-node dispatch and visitor return
  values, and drive every binding's dumper through the same explicit stack.
  Rename `TreeDumper` to `MarkupDumper` and remove the separate walking visitor
  protocols. Swift field views resolve typed relations through the same member
  syntax as scalar values while retaining flat, stack-safe storage. Align the
  bindings' callback names and organize shared support, nodes, and traversal
  under `common`, `markup`, and `visitor` (`Common`, `Markup`, and `Visitor` in Swift).

- Rename `TableAlignment` to the shared `Flow` value across Swift, Kotlin and
  ES, with `markdown_core_flow` and `MARKDOWN_CORE_FLOW_*` in C. Rename
  `TableColumn.alignment` to `flow` across all bindings. Enum values and wire
  numbers remain unchanged. Swift's `Dimensions` and `Flow` share
  `Common/Constraints.swift`.

- Rename `PlacementMode` to `Placement` across Swift, Kotlin and ES, and the C
  typedef to `markdown_core_placement`. Formula's `mode` field and the enum
  values remain unchanged.

- Rename the Markdown image node from `Media` to `Embedded` across C, Swift,
  Kotlin and ES, including visitors, kind names and canonical dumps. Fields,
  parsing behavior and numeric kind identifiers are unchanged.

- Parse nameless fenced containers with nullable `DirectiveBlock.name` across
  C, Swift, Kotlin and ES. Named and nameless forms share attributes, nesting
  and closer ownership; code and other opaque blocks retain their own fences.
  Add typed `DefinitionList` and `Definition` with inline terms, ordered block
  bodies and authored compactness. Reuse item indentation, block parsing and
  owned-field completion, with stack-safe traversal and allocation-failure tests.
  Close three Pandoc feature gaps and fix fenced-code scopes when a parent
  container's prefix ends before the code fence.

- Parse bibliography keys, citation groups and author tails into typed Cite
  values with ordered affixes, modes and scopes across C, Swift, Kotlin and ES.
  Resolve bare specimen labels document-wide while preserving every definition,
  duplicate, anonymous body and effective reset. Generalize ordered lists to
  alphabetic, Roman and default markers with all three delimiter spellings,
  bounded numeral accumulation and the nested-start rule. Share bracket,
  delimiter, definition ownership and iterative field completion operations;
  cover allocation failures, adversarial nesting and Pandoc agreements.

- Add always-on bracketed spans (`[text]{.class}`), superscript (`^text^`)
  and subscript (`~text~`) across C, Swift, Kotlin and ES, with typed models,
  exhaustive/walking visitors, transports, attributes and source scopes.
  Span uses the shared bracket and attribute operations. Script units use the
  shared delimiter stack, reject raw whitespace and empty bodies, and decode
  escaped spaces to NBSP only within a completed body. Single tilde now belongs
  to Subscript; Strikethrough requires two. Pin the deliberate oracle differences
  and cover nesting, opacity, allocation failure and linear source work.

- Generate heading anchors with Unicode simple lowercase, global explicit-anchor
  reservation and deterministic duplicate suffixes. Resolve full, collapsed and
  shortcut references to authored heading labels, including forward references;
  explicit reference definitions win. Share each final target through the
  existing resource model in C, Swift, Kotlin and ES. Preserve source scopes,
  cover allocation failure and linear work, and retire the P3/P4 Pandoc gaps.

- Attach normalized attributes to inline code, ATX/Setext headings, fenced code,
  links and media. Reference occurrences inherit definition attributes while
  retaining local anchors, duplicate declarations, typed dimensions and exact
  source scopes. Keep each binding's native collection and ownership model;
  encode and decode inherited definition values once. Fix Setext heading ends
  to stop at the underline. Add the pinned Pandoc 3.11 oracle gate and exact
  evidence for the dialect's deliberate attribute-merge difference.

- Add always-on `++inserted text++` as `Insertion(content)` across C, Swift, Kotlin,
  and ES, including typed visitors, JNI/Wasm transports and canonical dumps.
  Pin the insertion oracle and replay upstream, composition, source-scope,
  strict OOM and linear-work cases.

- Close the Obsidian evidence track across C, Swift, Kotlin and ES with shared
  composition fixtures, fixed fuzz inputs, HTML/comment boundary work probes
  and a mixed-ownership allocation-failure sweep. The supported subset covers
  cross links and embeds, marks, comments, inline/referenced footnotes, authored
  task markers, fixed-field Properties, block identifiers, callouts and media
  dimensions. Parsing and source ownership stay in the core; rendering, vault
  resolution and execution stay with consumers. The source snapshot is
  `obsidianmd/obsidian-help@d780d6b48a92ee6a150304b40ee888f322bf43bf`
  (read 2026-09-03); the dialect modules own the documented adaptations.

- Rename the canonical `Image` node to `Embedded` across C, Swift, Kotlin, ES,
  visitors and dumps. ES uses `kind: "embedded"`; C uses
  `MARKDOWN_CORE_KIND_EMBEDDED` and `markdown_core_node_dimensions`.
  The parser preserves the authored target without inferring its media type.

- Parse external image dimensions from complete `W`, `WxH`, `alt|W` and
  `alt|WxH` labels on C, Swift, Kotlin and ES. Direct and resolved images use
  the same rule; dimensions belong to each occurrence, preserve parsed alt
  content and scopes, and accept positive 32-bit values without leading zeros.
  Split workspace transclusions into `CrossEmbedded(dest, label, dimensions)`
  and ordinary cross links into `CrossLink(dest, label)`, removing the embedded
  flag. CrossEmbedded labels use the same size grammar,
  retaining only the raw label prefix. Ordinary cross-link labels and malformed
  suffixes remain unchanged. C exposes the shared `markdown_core_node_dimensions`.
  Replace separate image width/height fields with `Embedded.dimensions`, an optional
  node-independent `Dimensions(width, height?)` value across every public surface.

- Recognize opening callout metadata on C, Swift, Kotlin and ES. Preserve the
  authored type in `variant`, map `+`/`-` to `collapsed`, and parse the optional
  inline title before body content. Keep inherited nesting and lazy continuation;
  metadata never becomes a body heading, table header or block identifier.
  Titles participate in reference resolution, owned-field traversal and cleanup.

- Land O6 as document-owned metadata with ten direct optional fields: `name`,
  `title`, `subtitle`, `time`, `date`, `authors`, `keywords`, `abstract`, `state`,
  and `comment`. Ignore unknown names, unnamed text, comments, invalid values
  and later duplicates while preserving valid neighboring fields. Authors and
  keywords accept single strings, bracketed arrays and block lists; abstract
  and comment accept single-line text and `: |` literal prose. Preserve exact
  numeric text and the complete envelope scope across C, Swift, Kotlin and ES.
  Metadata stays outside Markup and visitors. Remove the metadata collection,
  record wrappers, per-field scopes, JSON root parser and source indexes.

- Recognize one authored Unicode scalar as a task marker on C, Swift, Kotlin,
  and ES, including `?`, `✓` and `🚀`. Consume the entire SP/TAB/VT/FF separator
  run before deciding the first block, and inspect only an item's opening
  prefix. Preserve the exact scalar in `ListItem.marker`; empty or multi-scalar
  candidates and prefixes without a separator retain their literal fallback.

- Recognize `^[inline note]` on C, Swift, Kotlin, and ES through the shared
  bracket algorithm. Store parsed inline bodies directly in document-owned
  Footnote values, merge both footnote forms by source position, and assign
  deterministic `inline-N` ids after reserving every authored id. Nested
  citations remain id edges, so traversal has no object cycles.

- Recognize `%%...%%` comments as `Comment` on C, Swift, Kotlin, and ES, the
  kind an HTML comment already produces. Inline, the body ends at the first
  later `%%` and is opaque to every other construct; on fence lines of their
  own, a block comment commits only when a closer line follows under the same
  container prefixes, and its literal keeps indentation and line endings as
  written. Nothing is stripped: a consumer that does not want comments drops
  the nodes.

- Recognize `==highlight==` as `Mark(content)` on C, Swift, Kotlin, and ES.
  Parse nested inline content through the shared delimiter stack, consume two
  equals signs per match, and retain unmatched single signs as text. Scopes
  cover the matched delimiters; code, formulas, HTML tokens, and cross links
  keep their bodies opaque.

- Recognize `[[...]]` and `![[...]]` as `CrossLink` on C, Swift, Kotlin and ES.
  Preserve raw paths, destination anchors and nullable labels, including escaped
  table pipes and authored empty labels. Formula bodies claim their bytes before
  later inline syntax, including a cross-link candidate containing a formula closer.

- Add universal `anchor` and ordered `Attributes(classes, records)` to every
  node on C, Swift, Kotlin, and ES. Directives now use the one shared Pandoc
  attribute operation: the last ID wins, an empty final ID clears it, classes
  append, and records preserve duplicates. Empty and absent containers have
  the same empty value. Directive names begin with a Unicode letter.
- Add document-owned Metadata values and optional image width/height across
  the facade and transports. Properties syntax and image dimension syntax
  follow in O6 and O9; O6 now produces metadata, while dimensions await O9.

- Unify tables as columns plus head/content/foot row groups on C, Swift, Kotlin,
  and ES. Remove row header flags, expose cell spans, and retain inline or block
  cell content directly. Escaped pipes now retain authored content coordinates.

Reconstruct the cmark-derived engine as the renamed, parser-only Markdown Core
product. This line adds the repository parser extensions and immutable AST
facade while removing renderer support and the caller-driven feed lifecycle.

- Remove the parse option surface: `Document.parse(source)` is the only entry
  point on every surface, the C facade's `markdown_core_parse_options` and
  `markdown_core_parse_options_init` are gone, and the Swift, Kotlin, and
  ECMAScript `ParseOptions` types with them. Every feature of the Markdown
  Core dialect is always recognized. Smart punctuation is removed with the
  options: quotation marks, hyphen runs, and periods are stored as written.
  The installed `markdown-core` CLI takes no `--profile`, `-e`, or `--smart`,
  and the test tree keeps no layer selection either: every fixture, oracle
  gate, and audit parses the one language, and each place the dialect
  deliberately leaves an oracle's language is registered against its exact
  inputs. Running the shipped language through the gates also showed that a
  `\\]` or `\\)` with nothing to close swallowed the bracket after it, so
  `[bar\\]` stopped being a reference, and that the text directive claimed
  the colon of `mailto:x@y.z` before the autolink pass ran. The formula
  scanner now leaves an unopened closer to the base language, and the
  autolink scanner claims a colon that an address follows, as cmark-gfm
  links it.
- Replace the lossy nullable task-list completion boolean with the authored
  `ListItem.marker` as an owned UTF-8 string and expose completion
  only as a derived binding convenience. Ordered lists now report their
  authored decimal `variant` and `period` or `parenthesis(closed=false)` delimiter on every
  public surface (M5).
- Unify specimen definitions with the citation model: `Document.specimens`
  owns `Specimen(id?, start?, content, scope)` values, and references use
  `CitationReferent.specimen(id)`. All bindings, transports, dumps and walks
  preserve the values; specimen syntax remains scheduled for P9b. Remove the
  reserved example list variant and item label field. Alphabetic and Roman
  variants retain `alpha(lowercased:)` and `roman(lowercased:)`.
- Add the `Comment` kind on every surface (M0). An inline HTML comment token
  is a `Comment` whose literal is the bytes between `<!--` and `-->`, empty
  for `<!-->` and `<!--->`, and an HTML block that opens with `<!--` and whose
  end line holds only whitespace after the first `-->` is a block `Comment`
  whose literal keeps its line endings; every other HTML block stays
  `HTMLBlock` as written. Nothing strips a comment any more: the C option bit
  and the tree pass that removed them are gone, and a consumer drops the nodes
  instead. Two scopes move with it. An HTML block that its own end condition
  closes now ends on that line rather than the line before, so `<pre>`,
  `<?...?>`, `<![CDATA[`, and comment blocks that span lines end at their
  terminator, and an ATX heading covers its whole line, closing sequence and
  trailing spaces included, as a paragraph does. The cmark and cmark-gfm gates
  project upstream's comment nodes to `Comment` with the delimiters removed,
  the remark gate does the same for mdast, the position ledger records where
  cmark ends those blocks early, and the comments module's HTML examples are a
  package fixture.
- Replace `Link.destination` and `Image.source` with `dest`, a tagged
  `Destination` value with the branches `url(String)` and
  `cross(path: String, anchor: String?)` (M1). Every link and image the
  grammar produces today carries the `url` branch, the complete decoded
  destination, empty for `[a]()` and `[a](<>)`; the `cross` branch is declared
  on every surface and produced by nothing until cross links land. The C
  facade's `markdown_core_node_destination` and `markdown_core_node_title`
  replace `markdown_core_node_link_properties` and
  `markdown_core_node_image_properties`, the dump prints the value as
  `dest=url("...")`, the Swift enum, Kotlin sealed interface, and ECMAScript
  union state both branches, and the cmark, cmark-gfm, remark, and Obsidian
  gates compare the real tagged value instead of wrapping a string. The
  links-and-images module's destination and autolink examples are a package
  fixture.
- Resolve every reference link and image (M2). A link reference definition
  produces no node: the parser consumes it into its reference map, which owns
  the definition's destination and title once, and every successful full,
  collapsed, shortcut, and autolink form is the `Link` or `Image` it names,
  with the definition's destination and title and its own occurrence scope.
  Every occurrence of one definition shares that one resource, so a long
  destination referenced many times is stored once in the C tree, sent once
  over the JNI and Wasm transports, and materialized once by every binding;
  `markdown_core_node_resource` answers the identity, and the expansion bound
  is re-derived around it. Only the parser writes a resource: the engine's
  `markdown_core_node_get_url`, `set_url`, `get_title`, and `set_title` are
  removed, a destination and title are read through the facade, a link built
  through the engine API or converted with `markdown_core_node_set_kind` is
  the link `[a]()` is, and an extension's per-node data lives beside the
  type-specific arm rather than in it. `LinkReference`, `ImageReference`,
  `ReferenceDefinition`, and `ReferenceForm` leave every surface with their
  accessors, `markdown_core_node_association` answers for the two footnote
  kinds only, and an unresolved reference or an invalid definition keeps the
  inherited literal text. The cmark and cmark-gfm gates no longer project a
  reference model, the remark gate resolves mdast's definitions inside its
  projection, and the order-independence audit compares the resolved links.
  The links-and-images module's resolved-reference examples join the package
  fixture.
- `Callout` replaces `BlockQuote` (M3). Every `>` container is a `Callout`
  with `variant`, `collapsed`, and `title`, which the callouts module's
  metadata rule fills in with `O8`; until then every callout is metadata-free,
  with a null variant, `collapsed=null`, and no title, and the inherited
  prefix, laziness, continuation, blank-line, and nesting rules are unchanged.
  `collapsed` is the fold marker as an optional boolean, like a list item's
  `checked`: null without a marker, false for `+`, true for `-`. A present
  title holds at least one node, so its first node is its presence on the C
  facade and its count is its presence on the wire. The kind is renamed on
  the C engine and facade, which gain `markdown_core_node_callout_properties`
  and `markdown_core_node_callout_title`; the dump prints `variant` and
  `collapsed` and nests a non-null title as a `Title` group before the
  content; every binding's model, visitors, walkers, and dumpers replace
  `BlockQuote` with `Callout` and visit the title before the content; the JNI
  payload and the Wasm result carry the three fields; and every fixture and
  golden containing a quote regenerates. The cmark, cmark-gfm, and remark
  projections state the metadata-free callout, the Obsidian
  `universal-callout-container` delta stays as the general projection of
  mdast `blockquote`, the containment ledger names `Callout`, the manifest
  gains `callout.variant.null`, `callout.collapsed.null`, and
  `callout.title.null`, and the base and callouts modules' metadata-free
  examples join the package fixture `dialect-callouts.txt`.
- Replace `FootnoteReference` and `FootnoteDefinition` with the citation model
  (M4). A footnote call is an inline `Cite` whose items are `Citation` values,
  and a footnote definition is a `Footnote` value the document owns through
  `Document.footnotes`, ordered by scope start and visited after the content;
  neither value is a `Markup` kind, a cite is a leaf, and the document's
  children count its content alone. An inherited `[^label]` call is a one-item
  cite whose `Citation` carries the `footnote` referent, the normalized label
  without the caret as its id, and empty prefix and suffix; the `bib` referent
  and `BibMode` are declared on every surface and produced by nothing until
  citations land with `P7`. Repeated calls share one footnote: the first
  definition of an id is the one they resolve to, a later definition of the
  same id is a footnote after it, a definition nobody calls is a footnote
  too, and the inherited block and bracket grammars are unchanged.
  `markdown_core_node_association` is removed; the C facade gains
  `markdown_core_node_cite_citations`, `markdown_core_citation_next`,
  `markdown_core_citation_scope`, `markdown_core_citation_referent`,
  `markdown_core_citation_prefix`, `markdown_core_citation_suffix`,
  `markdown_core_node_document_footnotes`, `markdown_core_footnote_next`,
  `markdown_core_footnote_scope`, `markdown_core_footnote_id`, and
  `markdown_core_footnote_content`. The dump prints a cite's items as
  `Citation` value lines with `CitationPrefix` and `CitationSuffix` groups and
  the document's footnotes as `Footnote` value lines after its content; every
  binding's model, visitors, walkers, and dumpers replace the two kinds with
  `Cite`, `Citation`, and `Footnote`, the walking visitors gain value callbacks
  for the two, and the JNI payload and the Wasm result carry the values as
  records. The cmark-gfm and remark projections lower upstream's footnote
  nodes to the same model and lift both sides' footnotes into one order for
  comparison, the manifest gains `citation.referent.footnote`,
  `citation.affix.empty`, `document.footnotes.empty`,
  `document.footnotes.populated`, `document.content-before-footnotes`, and
  `cite.items-in-order`, and the footnotes module's referenced-form examples
  join the package fixture `dialect-footnotes.txt`.
- Open one formula of a form at a time. A formula opener is a delimiter only
  while no opener of its form is unmatched, and a closer only while one is, so
  a body runs from its opener to the first closer of its form and an opener
  inside it is the body's own bytes: `\\(a \\(b\\) c\\)` is the formula
  `a \\(b` followed by text. Before, the inner pair formed first and the outer
  closer then took the outer opener across it, so every level of a nest built
  a literal the next level threw away, and a paragraph of thousands of nested
  `\\(` and `\\)` pairs took seconds; a pathological case pins twenty
  thousand.
- Raise the Swift package contract to Swift tools 6.3 and iOS 26/macOS 26,
  refresh Gradle, AGP, Kotlin, Node.js, pnpm, Emscripten, and SwiftLint
  pins, and audit every duplicated toolchain declaration for exact agreement.
  The Gradle 9.7.1 distribution checksum and rotated release-signing subkey are
  both pinned for wrapper and IDE-source dependency verification.
- Keep the C and Kotlin packages independent in JetBrains workspaces. Gradle
  IDE sync no longer projects the cross-package JNI graph through
  `android-runtime/cpp`; normal Android builds still compile that graph, while
  the canonical C project remains owned by CMake. Kotlin/Native IDE import
  generates declarations from the public header without building C archives;
  product and test KLIBs still build and embed those archives.
- Replace the cross-runtime hosted-runner metrics jobs with one non-blocking C
  parser comparison. PR comments omit the meaningless boundary column, reuse
  an exact-base-SHA artifact when available, and otherwise build and publish
  that baseline before measuring the head.
- Remove the obsolete line/branch coverage ratchet and its instrumented CI
  builds. Canonical AST cases, parser corpora, parity oracles, strict OOM and
  lifecycle tests remain the required semantic evidence instead of treating
  compiler, loader, and defensive wire branches as one quality score.
- Synchronize the CommonMark parser from cmark 0.29 through stable cmark 0.31.2,
  including published syntax, complexity/security, numeric-entity, Unicode 17,
  case-folding, entity-table, and scanner changes. Current cmark is the
  CommonMark authority; dormant cmark-gfm now judges only GFM extensions, with
  remark/mdast used for correction and supplementation.
- Keep the bytes of a footnote call whose label crosses a line ending, and read
  a label spelled with a character reference out of the source rather than out
  of a released buffer.
- Resolve a repeated footnote label to the definition that opens first, and
  keep the definition that does not win where it was written, instead of
  destroying it and everything inside it.
- Give an unresolved footnote call a source position instead of line zero.
- Stop the formula and directive extensions from changing what CommonMark
  emphasis means when they are attached.
- Test the flanking scan's bound before reading it, and stop the directive
  extension registering a byte its inline matcher cannot consume.
- Invalid directive attributes leave the directive standing and the braces
  available to ordinary inline parsing. Attribute recognition shares one
  index per input extent, bounding overlapping malformed and unclosed
  candidates linearly; allocation failures remain terminal.
- A formula body that begins and ends with a space or a line ending, and is not
  all whitespace, loses one from each end. It is both ends or neither:
  `text $$ mid$$ text` reports `" mid"`, because the space the rule wants at the
  end is not there.
- Remove the incremental parser lifecycle and file wrapper. Parsing is one
  synchronous source-to-document transaction; there is no feed, stream, edit,
  session, snapshot, or delta API.
- Make every allocation failure terminal. No hash-index failure may switch to
  sorting or a linear scan, and no allocation refusal may still return a
  document. The facade reports `MARKDOWN_CORE_ERROR_ALLOCATION_FAILED` through
  an immutable error value that allocates nothing itself.
- Remove the diagnostic list and its CLI, C ABI, test census, and recording
  hooks. Parse errors are the only failure channel.
- Guarantee concurrent use by independent parser instances: the engine has no
  writable process-global parser state or initialization registry, and parser,
  option, extension, allocation, and failure state is transaction-local.
- A node's `scope` is a pair of line/column BOUNDARIES saying which range of the
  source an element occupies — not a byte range, and no substring is taken with
  it. A block closed by a blank line therefore ends at column 0 of that line,
  which is what the cmark-family parser reports and what an editor needs.
- Remove source retention and the `Concrete`/line-index API. A parse returns
  only the immutable AST; consumers that need the Markdown text retain their
  own input.
- A link reference definition is a node. `ReferenceDefinition` sits at the byte
  where its `[` was written, in the container it was written in, carrying
  `label`, `identifier`, `destination` and `title`, which
  `markdown_core_node_definition_resource` reads. The baseline harvested the
  definition and discarded it, so nothing in the tree said the source had one.
- A reference is a node too. `LinkReference` and `ImageReference` carry the
  label as written, the identifier it matches by, and the `form` it was spelled
  in — `full`, `collapsed` or `shortcut` — instead of being flattened into a
  `Link` or an `Image` with the definition's destination copied into them.
  `markdown_core_node_reference_form` reads the form.
- A directive's label is a node of its own, `DirectiveLabel`, and its attributes
  are a list of name/value pairs rather than a string of normalized JSON. The
  list preserves each name's first-occurrence source order; duplicate values
  update or accumulate in that original slot instead of triggering a sort.
  `markdown_core_node_directive_attribute_at` reads one pair, and the dump
  prints `attributes=[k="v" class="x"]` where it printed JSON object text.
- `mode` is removed from `Code`, `CodeBlock`, `Directive`, `DirectiveBlock` and
  `FormulaBlock`, where it could only ever hold the one value its kind implies.
  `Formula` keeps it, because a formula is the one kind where it varies.
- `markdown_core_node_footnote_id` is replaced by
  `markdown_core_node_association`, which answers for all five kinds carrying a
  label and reports the label as written beside the normalized identifier it
  matches by. `markdown_core_node_directive_first_label_child` and
  `markdown_core_node_directive_first_content_child` are replaced by
  `markdown_core_node_directive_label`: a directive label remains `Markup`, but
  is a typed field rather than an element of the directive child/content list.
  `FootnoteDefinition.id` and
  `FootnoteReference.id` become `label` and `identifier` in all three bindings
  for the same reason.
- `ParseOptions.dollarFormulaDelimiters` and
  `ParseOptions.latexFormulaDelimiters` are removed from Swift, Kotlin and
  ECMAScript. Attaching `formula` is the only switch the extension has.
- A parse failure carries no scope. `markdown_core_error_get_scope` and
  `ParseError.scope` are removed from C, Swift, Kotlin and ECMAScript: an input
  the parser could not turn into a document has no extent to point at.
- `null` and `""` are different answers everywhere, and nothing folds one into
  the other. `null` means the source did not write the field; `""` means it
  wrote it and it was empty. An optional string is reported as
  `markdown_core_optional_string` in C — a value beside a presence flag,
  matching the optional Int and optional Bool the header already had — so
  `CodeBlock.info`, `CodeBlock.language`, `Link.title`, `Image.title` and
  `ReferenceDefinition.title` state which of the two they are.
- `Link.destination` and `Image.source` are no longer optional. `[a]()` and
  `[a](<>)` wrote a destination and wrote nothing in it, so both report `""`;
  a link with no destination at all is a `LinkReference`. The dump prints
  `destination=""` where it printed `destination=null`.
- `markdown_core_string_view` is renamed `markdown_core_string`. The `_view`
  suffix named a C++ type this is not; that the bytes are lent by the document
  rather than copied out of it is said in the header instead of in the name.
- The Swift binding says what the canonical AST contract says. `children` is
  `content` on every kind that has it, `List.isTight`, `ListItem.isChecked`,
  `CodeBlock.isFenced` and `CodeBlock.isClosed` drop an `is` the contract never
  had, and `List` reaches its `items` through the typed `[ListItem]` edge the
  contract names rather than through a generic child list. Kotlin and
  ECMAScript already agreed; the Swift model had drifted.

## 1.0.3 - 2026-07-15

- Add a single environment setup and validation entry point for local
  development, CI, IDE import, and release preparation.
- Refresh supported build runners and toolchains while keeping workflow policy
  audits focused on security and quality outcomes rather than Action versions.
- Harden PR concurrency, release staging, publication recovery, package audits,
  and cross-platform consumer validation.
- Add a reusable repository setup template covering platform-native bindings,
  stable quality gates, tag releases, and lessons learned from deployment.

## 1.0.2 - 2026-07-15

- Fix the Kotlin/JVM native loader so clean application shutdowns remove both
  the extracted JNI library and its temporary directory.
- Use JVM platform library-name mapping and non-overwriting extraction while
  preserving zero-configuration native loading from the published JAR.
- Fix Kotlin Multiplatform project import in Android Studio and IntelliJ IDEA so
  source sets remain visible after Gradle sync.
- Add a Gradle-backed `All Kotlin tests` IDE entry that runs every Kotlin test
  supported by the current host, including Android managed-device coverage.
- Expand consumer-facing package documentation and release guidance.

## 1.0.0 - 2026-07-15

- Establish the standalone Markdown Core C parser and read-only canonical AST
  facade without renderer APIs.
- Add coordinated SwiftPM, Kotlin Multiplatform/Maven Central, and
  ECMAScript/WASM packages backed by the same parser and canonical AST contract.
- Add cross-platform correctness, conformance, consumer, security, package
  content, performance, and release-support validation.
