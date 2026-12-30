import { spawnSync } from "node:child_process";
import assert from "node:assert/strict";
import { test } from "node:test";
import {
    Document,
    MarkdownCoreError,
    MarkupDumper,
    Profile,
    Session,
    Snapshot,
    markupEquals,
    walk
} from "../dist/index.js";
import { featureNames, featureRequires } from "../dist/feature.js";
import { TextDecoder, TextEncoder } from "node:util";
import { Worker } from "node:worker_threads";
// Past index.js for the instance itself: the heap is what this asserts about,
// and it is observable without the source carrying anything for the test.
import { native } from "../dist/runtime/native.js";
import { parseDocumentWithNative } from "../dist/runtime/parser.js";
import { Decoder } from "../dist/wire/node-decoder.js";
import { emptyVisitor } from "./visitor.mjs";
import { MessageWriter, nativeMessage } from "./wire.mjs";

test("ast: dimensions belong to each image occurrence while each one names its Reference", () => {
    const source = '![*alt*|2147483647x2][r] ![3][r] ![bad|01][r]\n\n[r]: /shared "title"\n';
    const document = Document.parse(source);
    const images = document.content[0].content.filter((node) => node.kind === "embed");
    assert.deepEqual(
        images.map((node) => node.dimensions),
        [{ width: 2147483647, height: 2 }, { width: 3, height: null }, null]
    );
    for (const image of images) {
        assert.deepEqual(image.dest, { kind: "reference", label: "r" });
        assert.equal(image.title, null);
    }
    const reference = document.reference("r");
    assert.equal(reference, document.content[1]);
    assert.deepEqual(reference.dest, { kind: "url", value: "/shared" });
    assert.equal(reference.title, "title");
    assert.equal(images[0].content[0].kind, "emphasis");
    assert.equal(images[0].content[0].content[0].literal, "alt");
    assert.equal(document.scope(images[0].content[0], source).end.column, 7);
    assert.deepEqual(images[1].content, []);
    assert.equal(images[2].content[0].literal, "bad|01");
    const events = [];
    walk(
        images[0],
        walkingVisitor((node, phase) => events.push(`${phase}:${nodeKindName(node)}`))
    );
    assert.deepEqual(events, [
        "enter:Embed",
        "enter:Emphasis",
        "enter:Text",
        "exit:Text",
        "exit:Emphasis",
        "exit:Embed"
    ]);
});

test("api: walker controls callback phases and propagates failures", () => {
    const document = Document.parse("text");
    const events = [];
    const observer = walkingVisitor((node, phase) => {
        events.push(`${phase}:${node.kind}`);
    });
    walk(document, observer);
    assert.deepEqual(events, [
        "enter:document",
        "enter:paragraph",
        "enter:text",
        "exit:text",
        "exit:paragraph",
        "exit:document"
    ]);
    const failure = new Error("exit failure");
    const failedEvents = [];
    const failing = walkingVisitor((node, phase) => {
        failedEvents.push(`${phase}:${node.kind}`);
        if (node.kind === "text" && phase === "exit") throw failure;
    });
    assert.throws(
        () => walk(document, failing),
        (error) => error === failure
    );
    assert.deepEqual(failedEvents, ["enter:document", "enter:paragraph", "enter:text", "exit:text"]);
    walk(Document.parse(""), failing);
    assert.deepEqual(failedEvents.slice(4), ["enter:document", "exit:document"]);
});

test("api: typed callbacks collect state and propagate failures", () => {
    const document = Document.parse("# Heading\n\nBody\n");
    const headings = [];
    walk(document, {
        ...emptyVisitor,
        heading(node, phase) {
            if (phase === "enter") headings.push(node.level);
        }
    });
    assert.deepEqual(headings, [1]);
    const failure = new Error("visitor failure");
    assert.throws(
        () =>
            walk(document, {
                ...emptyVisitor,
                document() {
                    throw failure;
                }
            }),
        (error) => error === failure
    );
});

test("api: walking dispatch is typed and preserves owned-field semantics", () => {
    const block = Document.parse(":::note[Title]\nBody\n:::\n").content[0];
    const events = [];
    walk(
        block,
        walkingVisitor((node, phase) => events.push(`${phase}:${nodeKindName(node)}`))
    );

    assert.deepEqual(events, [
        "enter:DirectiveBlock",
        "enter:DirectiveLabel",
        "enter:Text",
        "exit:Text",
        "exit:DirectiveLabel",
        "enter:Paragraph",
        "enter:Text",
        "exit:Text",
        "exit:Paragraph",
        "exit:DirectiveBlock"
    ]);
    assert.deepEqual(block.content.map(nodeKindName), ["Paragraph"]);

    const source = "| a |\n| --- |\n| b |\n";
    const document = Document.parse(source);
    const table = document.content[0];
    const tableRowKinds = [];
    walk(
        table,
        walkingVisitor((node, phase) => {
            if (phase === "enter" && node.kind === "tableRow")
                tableRowKinds.push(document.scope(node, source).start.line);
        })
    );
    assert.deepEqual(tableRowKinds, [1, 3]);
});

test("ast: marks retain typed content and walk both phases after native release", () => {
    const document = Document.parse("==a *b*==");
    const mark = document.content[0].content[0];
    const counts = [];
    walk(mark, {
        ...emptyVisitor,
        mark: (node, phase) => {
            if (phase === "enter") counts.push(node.content.length);
        }
    });
    assert.deepEqual(counts, [2]);
    const events = [];
    walk(
        mark,
        walkingVisitor((node, phase) => events.push(`${phase}:${node.kind}`))
    );
    assert.deepEqual(events, [
        "enter:mark",
        "enter:text",
        "exit:text",
        "enter:emphasis",
        "enter:text",
        "exit:text",
        "exit:emphasis",
        "exit:mark"
    ]);
    assert.equal(mark.content[1].content[0].literal, "b");
    assert.deepEqual(document.scope(mark, "==a *b*=="), { start: { line: 1, column: 1 }, end: { line: 1, column: 9 } });
});

test("ast: insertions retain typed content and walk both phases after native release", () => {
    const document = Document.parse("++a *b*++");
    const insertion = document.content[0].content[0];
    const counts = [];
    walk(insertion, {
        ...emptyVisitor,
        insertion: (node, phase) => {
            if (phase === "enter") counts.push(node.content.length);
        }
    });
    assert.deepEqual(counts, [2]);
    const events = [];
    walk(
        insertion,
        walkingVisitor((node, phase) => events.push(`${phase}:${node.kind}`))
    );
    assert.deepEqual(events, [
        "enter:insertion",
        "enter:text",
        "exit:text",
        "enter:emphasis",
        "enter:text",
        "exit:text",
        "exit:emphasis",
        "exit:insertion"
    ]);
    assert.equal(insertion.content[1].content[0].literal, "b");
    assert.deepEqual(document.scope(insertion, "++a *b*++"), {
        start: { line: 1, column: 1 },
        end: { line: 1, column: 9 }
    });
});

test("ast: spans retain typed content and walk both phases after native release", () => {
    const document = Document.parse("[a *b*]{}");
    const span = document.content[0].content[0];
    const counts = [];
    walk(span, {
        ...emptyVisitor,
        span: (node, phase) => {
            if (phase === "enter") counts.push(node.content.length);
        }
    });
    assert.deepEqual(counts, [2]);
    const events = [];
    walk(
        span,
        walkingVisitor((node, phase) => events.push(`${phase}:${node.kind}`))
    );
    assert.deepEqual(events, [
        "enter:span",
        "enter:text",
        "exit:text",
        "enter:emphasis",
        "enter:text",
        "exit:text",
        "exit:emphasis",
        "exit:span"
    ]);
    assert.equal(span.content[1].content[0].literal, "b");
    assert.deepEqual(document.scope(span, "[a *b*]{}"), { start: { line: 1, column: 1 }, end: { line: 1, column: 9 } });
});

test("ast: superscripts retain typed content and walk both phases after native release", () => {
    const document = Document.parse("^a*b*^");
    const superscript = document.content[0].content[0];
    const counts = [];
    walk(superscript, {
        ...emptyVisitor,
        superscript: (node, phase) => {
            if (phase === "enter") counts.push(node.content.length);
        }
    });
    assert.deepEqual(counts, [2]);
    const events = [];
    walk(
        superscript,
        walkingVisitor((node, phase) => events.push(`${phase}:${node.kind}`))
    );
    assert.deepEqual(events, [
        "enter:superscript",
        "enter:text",
        "exit:text",
        "enter:emphasis",
        "enter:text",
        "exit:text",
        "exit:emphasis",
        "exit:superscript"
    ]);
    assert.equal(superscript.content[1].content[0].literal, "b");
    assert.deepEqual(document.scope(superscript, "^a*b*^"), {
        start: { line: 1, column: 1 },
        end: { line: 1, column: 6 }
    });
});

test("ast: subscripts retain typed content and walk both phases after native release", () => {
    const document = Document.parse("~a*b*~");
    const subscript = document.content[0].content[0];
    const counts = [];
    walk(subscript, {
        ...emptyVisitor,
        subscript: (node, phase) => {
            if (phase === "enter") counts.push(node.content.length);
        }
    });
    assert.deepEqual(counts, [2]);
    const events = [];
    walk(
        subscript,
        walkingVisitor((node, phase) => events.push(`${phase}:${node.kind}`))
    );
    assert.deepEqual(events, [
        "enter:subscript",
        "enter:text",
        "exit:text",
        "enter:emphasis",
        "enter:text",
        "exit:text",
        "exit:emphasis",
        "exit:subscript"
    ]);
    assert.equal(subscript.content[1].content[0].literal, "b");
    assert.deepEqual(document.scope(subscript, "~a*b*~"), {
        start: { line: 1, column: 1 },
        end: { line: 1, column: 6 }
    });
});

test("api: the dialect has no switches, so a plain parse recognizes every feature", () => {
    // One witness per feature that used to sit behind a `ParseOptions`
    // field, and one for the substitution smart punctuation used to make.
    assert.equal(Document.parse("| a |\n| --- |\n| b |\n").content[0].kind, "table");
    for (const [source, witness] of [
        ["~~x~~\n", "Strikethrough scope="],
        ["www.example.com\n", "Link scope="],
        ["- [x] task\n", "status=done"],
        ["ref[^a]\n\n[^a]: note\n", "Cite scope="],
        ["$x$\n", "Formula scope="],
        [":badge[label]\n", "Directive scope="],
        ['"quotes" -- ...\n', 'literal="\\"quotes\\" -- ..."']
    ]) {
        assert.ok(Document.parse(source).dump(source).includes(witness), `${witness} for ${JSON.stringify(source)}`);
    }
});

test("ast: typed fields are copied from the native result", () => {
    const document = Document.parse("3. item\n\n| a |\n| :-: |\n| b |\n");
    assert.equal(document.content[0].flavor, "ordered");
    assert.equal(document.content[0].start, 3);
    assert.deepEqual(
        document.content[1].columns.map((column) => column.flow),
        ["center"]
    );
});

test("ast: the document dumps itself and any of its nodes from the source", () => {
    const source = "# Heading\n";
    const document = Document.parse(source);
    assert.equal(document.dump(source), MarkupDumper.dump(document, source));
    assert.match(document.dump(document.content[0], source), /^Heading scope=1:1..1:9 /);
    assert.equal(document.dump(document.content[0], source), MarkupDumper.dump(document, document.content[0], source));
    // Only the contract's fields are enumerable; the unit, the tables and the
    // queries are the document's.
    assert.deepEqual(Object.keys(document), ["kind", "id", "span", "anchor", "attributes", "content", "metadata"]);
    assert.deepEqual(Object.keys(document.content[0]), [
        "kind",
        "id",
        "span",
        "anchor",
        "attributes",
        "level",
        "content"
    ]);
});

test("unicode: UTF-8 survives native document release", () => {
    const document = Document.parse("héllo 🚀 中文\n");
    assert.equal(document.content[0].content[0].literal, "héllo 🚀 中文");
    for (let index = 0; index < 300; index += 1) Document.parse("# copy\n");
    assert.equal(document.content[0].content[0].literal, "héllo 🚀 中文");
});

test("errors: empty input is valid", () => {
    assert.deepEqual(Document.parse("").content, []);
    const empty = Document.parse("");
    assert.deepEqual(empty.scope(empty, ""), { start: { line: 1, column: 1 }, end: { line: 1, column: 0 } });
    const accent = Document.parse("é", { unit: "utf8" });
    assert.deepEqual(accent.scope(accent, "é"), { start: { line: 1, column: 1 }, end: { line: 1, column: 2 } });
});

test("errors: allocation failure is terminal across the WASM boundary", () => {
    let parseCalled = false;
    const allocationFailure = {
        memory: new globalThis.WebAssembly.Memory({ initial: 1 }),
        markdown_core_alloc: () => 0,
        markdown_core_release: () => {},
        markdown_core_wire_parse: () => {
            parseCalled = true;
            return 0;
        },
        markdown_core_wire_free: () => {}
    };
    assert.throws(
        () => parseDocumentWithNative(allocationFailure, "text", "utf16"),
        (error) => error instanceof MarkdownCoreError && error.code === "allocationFailed"
    );
    assert.equal(parseCalled, false, "the runtime must not parse or fall back after allocation refusal");

    const memory = new globalThis.WebAssembly.Memory({ initial: 1 });
    const result = new MessageWriter().error(1);
    new Uint8Array(memory.buffer, 64, result.length).set(result);
    const frees = [];
    const freedResults = [];
    const nativeFailure = {
        memory,
        markdown_core_alloc: () => 8,
        markdown_core_release: (pointer) => frees.push(pointer),
        markdown_core_wire_parse: () => 64,
        markdown_core_wire_free: (pointer) => freedResults.push(pointer)
    };
    assert.throws(
        () => parseDocumentWithNative(nativeFailure, "text", "utf16"),
        (error) => error instanceof MarkdownCoreError && error.code === "allocationFailed"
    );
    assert.deepEqual(freedResults, [64]);
    assert.deepEqual(frees, [8]);
});

test("ownership: a definition crosses the boundary once, as its Reference, however often it is named", () => {
    // Each occurrence names the definition by its normalized label, so
    // growing the definition grows the message by the definition, never by
    // the definition times its occurrences.
    const count = 20_000;
    const source = (size) => {
        const destination = `/${"u".repeat(size)}`;
        const classes = Array.from({ length: size }, () => ".c").join(" ");
        return `[a]: ${destination} {#${"a".repeat(size)} ${classes} k=${destination}}\n\n${"[a]\n\n".repeat(count)}`;
    };
    const size = 1024;
    const growth = nativeMessage(source(size)).length - nativeMessage(source(1)).length;
    const authored = source(size).length - source(1).length;
    assert.ok(growth < 2 * authored, `the message grew ${growth} bytes for ${authored} authored bytes`);

    const destination = `/${"u".repeat(size)}`;
    const document = Document.parse(source(size));
    const [reference, ...blocks] = document.content;
    assert.equal(reference.kind, "reference");
    assert.deepEqual(document.references, [reference]);
    assert.equal(reference.label, "a");
    assert.deepEqual(reference.dest, { kind: "url", value: destination });
    assert.equal(reference.title, null);
    assert.equal(reference.anchor, "a".repeat(size));
    assert.deepEqual(
        reference.attributes.classes,
        Array.from({ length: size }, () => "c")
    );
    assert.deepEqual(reference.attributes.records, [{ name: "k", value: destination }]);
    const links = blocks.map((block) => block.content[0]);
    assert.equal(links.length, count);
    assert.ok(
        links.every(
            (link) =>
                link.kind === "link" &&
                link.dest.kind === "reference" &&
                link.dest.label === "a" &&
                link.title === null &&
                link.anchor === null &&
                link.attributes.classes.length === 0 &&
                link.attributes.records.length === 0
        ),
        "every occurrence holds its own label and only its own attributes"
    );
    assert.equal(document.reference("a"), reference);
});

test("ownership: forward references name their definition without its attributes", () => {
    const count = 5_000;
    const source = (size) => `${"[Target]\n\n".repeat(count)}[Target]: /t {#${"a".repeat(size)} .ref k=1}\n`;
    const size = 1024;
    const anchor = "a".repeat(size);
    // The anchor crosses once, on the definition, whatever the number of
    // references.
    const growth = nativeMessage(source(size)).length - nativeMessage(source(1)).length;
    assert.ok(growth < 2 * (size - 1), `the message grew ${growth} bytes`);
    const document = Document.parse(source(size));
    const definition = document.content[count];
    const links = document.content.slice(0, count).map((paragraph) => paragraph.content[0]);
    assert.equal(definition.anchor, anchor);
    assert.deepEqual(links[0].dest, { kind: "reference", label: "target" });
    assert.ok(links.every((link) => link.dest.kind === "reference" && link.dest.label === "target"));
    assert.ok(links.every((link) => link.anchor === null && link.title === null));
    assert.deepEqual(links[0].attributes, { classes: [], records: [] });
    assert.deepEqual(document.references, [definition]);
    assert.equal(document.reference("target"), definition);
});

test("ast: an ordinary quote is a metadata-free callout", () => {
    const source = "> quote\n";
    const document = Document.parse(source);
    const [callout] = document.content;
    assert.equal(callout.kind, "callout");
    assert.equal(callout.variant, null);
    assert.equal(callout.collapsed, null);
    assert.equal(callout.title, null);
    assert.equal(callout.content.length, 1);
    assert.equal(
        document.dump(source),
        "Document scope=1:1..1:7 anchor=null attributes={} children=1\n" +
            "└── Callout scope=1:1..1:7 anchor=null attributes={} variant=null collapsed=null children=1\n" +
            "    └── Paragraph scope=1:3..1:7 anchor=null attributes={} children=1\n" +
            '        └── Text scope=1:3..1:7 anchor=null attributes={} literal="quote" children=0\n'
    );
});

test("ast: authored callout title walks before body after native release", () => {
    const callout = Document.parse("> [!CuStOm]- **T**\n> body\n").content[0];
    assert.equal(callout.variant, "CuStOm");
    assert.equal(callout.collapsed, true);
    assert.deepEqual(callout.title.map(nodeKindName), ["Strong"]);
    assert.deepEqual(callout.content.map(nodeKindName), ["Paragraph"]);
    assert.equal(callout.title[0].content[0].literal, "T");
    const events = [];
    walk(
        callout,
        walkingVisitor((node, phase) => events.push(`${phase}:${nodeKindName(node)}`))
    );
    assert.deepEqual(events, [
        "enter:Callout",
        "enter:Strong",
        "enter:Text",
        "exit:Text",
        "exit:Strong",
        "enter:Paragraph",
        "enter:Text",
        "exit:Text",
        "exit:Paragraph",
        "exit:Callout"
    ]);
    const [comment, empty] = Document.parse("> [!note]+ %%t%%\n\n> [!note]\n").content;
    assert.equal(comment.collapsed, false);
    assert.equal(comment.title[0].kind, "comment");
    assert.equal(comment.title[0].literal, "t");
    assert.deepEqual(comment.content, []);
    assert.equal(empty.title, null);
    assert.equal(empty.collapsed, null);
});

test("ast: a title is decoded before the content and dumped as a group", () => {
    // The title is a node-valued field written before the content, whose
    // count is present exactly when a title was authored. This message is
    // written by hand: a document holding one collapsed `note` callout whose
    // title is the text `T` and whose content is empty. Spans are bytes of
    // the source: the title's is its own byte, 11 past the callout's start.
    const bytes = new MessageWriter()
        .text("T", { span: [11, 12] })
        .record("callout", { span: [0, 12] })
        .optional("note", MessageWriter.prototype.string)
        .optional(true, MessageWriter.prototype.bool)
        .optional(1, MessageWriter.prototype.u32)
        .u32(0)
        .root(1, { span: [0, 12] })
        .document();

    const document = decoder(bytes).decode();
    const source = "> [!note]- T";
    const [callout] = document.content;
    assert.equal(callout.kind, "callout");
    assert.equal(callout.variant, "note");
    assert.equal(callout.collapsed, true);
    assert.deepEqual(
        callout.title.map((child) => [child.kind, child.literal]),
        [["text", "T"]]
    );
    assert.deepEqual(callout.content, []);
    assert.equal(
        MarkupDumper.dump(document, source),
        "Document scope=1:1..1:12 anchor=null attributes={} children=1\n" +
            '└── Callout scope=1:1..1:12 anchor=null attributes={} variant="note" collapsed=true children=0\n' +
            "    └── Title children=1\n" +
            '        └── Text scope=1:12..1:12 anchor=null attributes={} literal="T" children=0\n'
    );
    assert.deepEqual(callout.span, { start: 0, end: 12 });
    assert.deepEqual(callout.title[0].span, { start: 11, end: 12 });
    assert.deepEqual(document.scope(callout.title[0], source), {
        start: { line: 1, column: 12 },
        end: { line: 1, column: 12 }
    });
    const events = [];
    walk(
        callout,
        walkingVisitor((visited, phase) => events.push(`${phase}:${nodeKindName(visited)}`))
    );
    assert.deepEqual(events, ["enter:Callout", "enter:Text", "exit:Text", "exit:Callout"]);
});

test("robustness: a large document crosses the WASM boundary in one AST result", () => {
    const unit = "## Section\n\nParagraph with **strong**, [link](https://example.com), and 🚀.\n\n";
    let parseCalls = 0;
    let resultFrees = 0;
    const countedNative = {
        memory: native.memory,
        markdown_core_alloc: native.markdown_core_alloc,
        markdown_core_release: native.markdown_core_release,
        markdown_core_wire_parse: (...arguments_) => {
            parseCalls += 1;
            return native.markdown_core_wire_parse(...arguments_);
        },
        markdown_core_wire_free: (result) => {
            resultFrees += 1;
            native.markdown_core_wire_free(result);
        }
    };
    assert.equal(parseDocumentWithNative(countedNative, unit.repeat(5_000), "utf16").content.length, 10_000);
    assert.equal(parseCalls, 1, "AST transfer must be independent of node and field count");
    assert.equal(resultFrees, 1, "the one native result must be released exactly once");
    assert.deepEqual(
        Object.keys(native).filter((name) => name.startsWith("markdown_core_node_")),
        [],
        "per-node WASM accessors must not return through the export surface"
    );
});

test("robustness: uncapped list nesting remains traversable", () => {
    // Records arrive in post-order and the decoder builds them on a heap
    // stack, so depth is data rather than native or JS call-stack use.
    const depth = 10_000;
    const document = Document.parse("- ".repeat(depth) + "leaf\n");
    let entered = 0;
    let exited = 0;
    walk(
        document,
        walkingVisitor((_node, phase) => {
            if (phase === "enter") entered += 1;
            else exited += 1;
        })
    );
    assert.equal(entered, exited);
    assert.ok(entered > depth * 2);

    let node = document.content[0];
    for (let index = 0; index < depth; index += 1) {
        assert.equal(node.kind, "list");
        assert.equal(node.items.length, 1);
        node = node.items[0].content[0];
    }
    assert.equal(node.kind, "paragraph");
});

function decoder(bytes, unit = "utf16") {
    return new Decoder(bytes, unit);
}

function walkingVisitor(callback) {
    return Object.fromEntries(Object.keys(emptyVisitor).map((method) => [method, callback]));
}

function nodeKindName(node) {
    return node.kind[0].toUpperCase() + node.kind.slice(1);
}

test("ast: inline notes are owned by their referents and definitions stay where they were written", () => {
    const source = "^[^[x]]\n\n[^inline-1]: authored\n";
    const document = Document.parse(source);
    // The table lists every footnote in source order, inline notes included.
    assert.deepEqual(
        document.footnotes.map((note) => [note.label, note.content[0].kind]),
        [
            [null, "cite"],
            [null, "text"],
            ["inline-1", "paragraph"]
        ]
    );
    const [outer, inner, authored] = document.footnotes;
    const citation = document.content[0].content[0].citations[0];
    assert.deepEqual(citation.referent, { kind: "footnote", target: { kind: "note", footnote: outer } });
    assert.equal(citation.referent.target.footnote, outer);
    assert.equal(outer.content[0].citations[0].referent.target.footnote, inner);
    // The referenced definition is a block in the content that holds it.
    assert.equal(document.content[1], authored);
    // A lookup names the first definition of a label; an inline note has none.
    assert.equal(document.footnote("inline-1"), authored);
    assert.equal(document.footnote("inline-2"), null);
    const events = [];
    walk(
        document,
        walkingVisitor((node, phase) => events.push(`${phase}:${nodeKindName(node)}`))
    );
    assert.deepEqual(events, [
        "enter:Document",
        "enter:Paragraph",
        "enter:Cite",
        "enter:Citation",
        "enter:Footnote",
        "enter:Cite",
        "enter:Citation",
        "enter:Footnote",
        "enter:Text",
        "exit:Text",
        "exit:Footnote",
        "exit:Citation",
        "exit:Cite",
        "exit:Footnote",
        "exit:Citation",
        "exit:Cite",
        "exit:Paragraph",
        "enter:Footnote",
        "enter:Paragraph",
        "enter:Text",
        "exit:Text",
        "exit:Paragraph",
        "exit:Footnote",
        "exit:Document"
    ]);
    // A note covers `^[...]` while its citation covers only the content.
    assert.deepEqual(outer.span, { start: 0, end: 7 });
    assert.deepEqual(document.scope(outer, source), { start: { line: 1, column: 1 }, end: { line: 1, column: 7 } });
    assert.deepEqual(document.scope(citation, source), {
        start: { line: 1, column: 3 },
        end: { line: 1, column: 6 }
    });
});

test("ast: repeated calls name one definition by label, and definitions are content", () => {
    // M4: repeated calls name one footnote by label with empty affixes; the
    // footnote is a block of the content, walked where it was written.
    const source = "[^a] [^a]\n\n[^a]: once\n\n[^a]: twice\n";
    const document = Document.parse(source);
    const [paragraph, once, twice] = document.content;
    const cite = paragraph.content[0];
    assert.equal(cite.kind, "cite");
    assert.equal(cite.citations.length, 1);
    assert.deepEqual(cite.citations[0].referent, { kind: "footnote", target: { kind: "label", value: "a" } });
    assert.deepEqual(cite.citations[0].prefix, []);
    assert.deepEqual(cite.citations[0].suffix, []);
    assert.deepEqual(document.scope(cite.citations[0], source), {
        start: { line: 1, column: 2 },
        end: { line: 1, column: 3 }
    });
    assert.deepEqual([once.kind, once.label, twice.kind, twice.label], ["footnote", "a", "footnote", "a"]);
    assert.deepEqual(document.footnotes, [once, twice]);
    assert.equal(document.footnote("a"), once);
    assert.equal(document.footnote("A"), null);
    assert.equal(
        document.dump(source),
        "Document scope=1:1..5:11 anchor=null attributes={} children=3\n" +
            "├── Paragraph scope=1:1..1:9 anchor=null attributes={} children=3\n" +
            "│   ├── Cite scope=1:1..1:4 anchor=null attributes={} children=1\n" +
            '│   │   └── Citation scope=1:2..1:3 anchor=null attributes={} referent=footnote(label="a") children=0\n' +
            "│   │       ├── CitationPrefix children=0\n" +
            "│   │       └── CitationSuffix children=0\n" +
            '│   ├── Text scope=1:5..1:5 anchor=null attributes={} literal=" " children=0\n' +
            "│   └── Cite scope=1:6..1:9 anchor=null attributes={} children=1\n" +
            '│       └── Citation scope=1:7..1:8 anchor=null attributes={} referent=footnote(label="a") children=0\n' +
            "│           ├── CitationPrefix children=0\n" +
            "│           └── CitationSuffix children=0\n" +
            '├── Footnote scope=3:1..4:0 anchor=null attributes={} label="a" children=1\n' +
            "│   └── Paragraph scope=3:7..3:10 anchor=null attributes={} children=1\n" +
            '│       └── Text scope=3:7..3:10 anchor=null attributes={} literal="once" children=0\n' +
            '└── Footnote scope=5:1..5:11 anchor=null attributes={} label="a" children=1\n' +
            "    └── Paragraph scope=5:7..5:11 anchor=null attributes={} children=1\n" +
            '        └── Text scope=5:7..5:11 anchor=null attributes={} literal="twice" children=0\n'
    );
    const events = [];
    walk(
        document,
        walkingVisitor((node, phase) => {
            if (phase === "enter") events.push(nodeKindName(node));
        })
    );
    assert.deepEqual(events, [
        "Document",
        "Paragraph",
        "Cite",
        "Citation",
        "Text",
        "Cite",
        "Citation",
        "Footnote",
        "Paragraph",
        "Text",
        "Footnote",
        "Paragraph",
        "Text"
    ]);
});

test("robustness: repeated parse and release remains stable", () => {
    for (let index = 0; index < 2_000; index += 1) {
        assert.equal(Document.parse("# Copy\n\n- [x] item 🚀\n").content.length, 2);
    }
});

test("robustness: the heap grows, and a document larger than the initial one parses", () => {
    // The default heap is 16 MiB and a parse needs several times its input, so
    // before -sALLOW_MEMORY_GROWTH=1 anything past about 1.6 MiB did not fail --
    // it stopped returning. A fixed reservation only moves that cliff.
    const paragraph = "lorem ipsum dolor sit amet consectetur adipiscing elit\n\n";
    const source = paragraph.repeat(Math.round((4 * 1024 * 1024) / paragraph.length));
    const before = native.memory.buffer.byteLength;

    const document = Document.parse(source);

    // The heap GREW rather than merely having been large enough to start with,
    // which is the other way this could have been made to pass and is the one
    // that leaves the cliff in place.
    assert.ok(native.memory.buffer.byteLength > before, "parsing 4 MiB must have grown the heap");
    assert.equal(document.content.length, Math.round((4 * 1024 * 1024) / paragraph.length));
    assert.equal(document.content[0].kind, "paragraph");

    // Read a string AFTER the growth: every view this runtime takes must be
    // constructed after the last call that could have detached the buffer, and
    // a stale one throws here rather than anywhere a user would see it.
    const withLink = Document.parse(`${source}[a](/u "t")\n`);
    const link = withLink.content.at(-1).content[0];
    assert.equal(link.kind, "link");
    assert.deepEqual(link.dest, { kind: "url", value: "/u" });
    assert.equal(link.title, "t");
});

test("ast: the decoder's reference, formula, list and empty-string arms are exercised", () => {
    // Decoder arms that no other suite reaches, and each is an ordinary
    // language feature rather than a defensive branch: a Reference and the
    // occurrences that name it, a formula's placement, an ordered list's flavour, and
    // requirement 14's "written and empty" answer, which is the one a `null`
    // would be confused with.
    const document = Document.parse(
        ['[foo]: /url "t"', "", "See [foo] and [x][foo] and $$x$$ and [a]().", "", "3. one", "4. two", ""].join("\n")
    );

    // The definition is a Reference where it was written, holding its
    // destination and title; each occurrence is a link whose destination is
    // the `reference` branch naming its label, with no title of its own.
    const [definition, paragraph, list] = document.content;
    assert.equal(definition.kind, "reference");
    assert.equal(definition.label, "foo");
    assert.deepEqual(definition.dest, { kind: "url", value: "/url" });
    assert.equal(definition.title, "t");
    const references = paragraph.content.filter((node) => node.kind === "link" && node.dest.kind === "reference");
    assert.deepEqual(
        references.map((node) => [node.dest, node.title]),
        [
            [{ kind: "reference", label: "foo" }, null],
            [{ kind: "reference", label: "foo" }, null]
        ]
    );
    assert.equal(document.reference("foo"), definition);

    const formula = paragraph.content.find((node) => node.kind === "formula");
    assert.equal(formula.mode, "standalone");
    assert.equal(formula.literal, "x");

    // `[a]()` WROTE a destination and wrote nothing in it. Empty is not absent:
    // the tagged value is the `url` branch holding the empty string. It is the
    // paragraph's third link, after the two resolved references.
    const links = paragraph.content.filter((node) => node.kind === "link");
    assert.equal(links.length, 3);
    assert.deepEqual(links[2].dest, { kind: "url", value: "" });
    assert.equal(links[2].title, null);

    assert.equal(list.kind, "list");
    assert.equal(list.flavor, "ordered");
    assert.equal(list.start, 3);
    assert.equal(list.items.length, 2);
});

test("errors: a native failure maps its status by value across the WASM boundary", () => {
    // A failure message is its `markdown_core_status` and nothing else; each
    // status names one code, by its value, not by position.
    for (const [status, code] of [
        [1, "allocationFailed"],
        [2, "outOfBounds"],
        [3, "kindMismatch"],
        [4, "staleRevision"],
        [5, "invalidEdit"],
        [6, "sessionClosed"],
        [7, "invalidProfile"]
    ]) {
        assert.throws(
            () => decoder(new MessageWriter().error(status)).decode(),
            (error) =>
                error instanceof MarkdownCoreError &&
                error instanceof Error &&
                error.name === "MarkdownCoreError" &&
                error.code === code
        );
    }
});

test("errors: scope and dump reject a source that ends before the node", () => {
    const source = "a\n\n# b\n";
    const document = Document.parse(source);
    const heading = document.content[1];
    const outOfBounds = (error) => error instanceof MarkdownCoreError && error.code === "outOfBounds";
    // The heading and the document end at byte 6, before the final line
    // feed: a source of 5 bytes does not cover them, one of 6 does. UTF-16 is
    // the unit whose columns read the source's bytes.
    const short = source.slice(0, 5);
    assert.throws(() => document.scope(heading, short), outOfBounds);
    assert.throws(() => document.scope(document, short), outOfBounds);
    assert.throws(() => document.dump(short), outOfBounds);
    assert.throws(() => document.dump(heading, short), outOfBounds);
    assert.throws(() => MarkupDumper.dump(document, short), outOfBounds);
    assert.throws(() => MarkupDumper.dump(document, heading, short), outOfBounds);
    assert.throws(() => document.scope(heading, ""), outOfBounds);
    const covering = source.slice(0, 6);
    assert.deepEqual(document.scope(heading, covering), { start: { line: 3, column: 1 }, end: { line: 3, column: 3 } });
    assert.match(document.dump(heading, covering), /^Heading scope=3:1..3:3 /);
    // A node that ends where the short source does is still covered.
    assert.deepEqual(document.scope(document.content[0], "a"), {
        start: { line: 1, column: 1 },
        end: { line: 1, column: 1 }
    });
});

test("errors: nodeAt rejects a line or column that is not an integer of at least 1", () => {
    const source = "é🚀x\n";
    for (const unit of ["utf16", "utf8"]) {
        const document = Document.parse(source, { unit });
        for (const [line, column] of [
            [0, 1],
            [1, 0],
            [-1, 1],
            [1, -1],
            [1.5, 2],
            [1, 1.5],
            [Number.NaN, 2],
            [1, Number.NaN],
            [Number.POSITIVE_INFINITY, 1],
            [1, Number.POSITIVE_INFINITY]
        ]) {
            assert.throws(
                () => document.nodeAt({ line, column }, source),
                (error) => error instanceof MarkdownCoreError && error.code === "outOfBounds",
                `${unit} ${line}:${column}`
            );
        }
        // Integer positions past the source or its lines are real answers.
        assert.equal(document.nodeAt({ line: 3, column: 1 }, source), null);
        assert.equal(document.nodeAt({ line: 1, column: 2 ** 40 }, source), null);
        assert.equal(document.nodeAt({ line: 1, column: 1 }, ""), null);
    }
});

test("ast: ids up to 2^53 - 1 and definition tables decode exactly", () => {
    const decode = (writer) => decoder(writer.document()).decode();
    assert.equal(
        decode(new MessageWriter().text("t", { id: 2 ** 53 - 1 }).root(1, { id: 1 })).content[0].id,
        2 ** 53 - 1
    );
    const note = new MessageWriter().record("footnote", { id: 7 }).bool(false).u32(0);
    assert.equal(decode(note.root(1, { footnotes: [7] })).footnotes[0].id, 7);
});

test("ast: References, reference destinations and the reference label table decode exactly", () => {
    // Destination: url(0) | cross(1) | reference(2). A Reference record is
    // its label, its destination and its title; the label table pairs each
    // label that resolves with the id of its Reference.
    const bytes = new MessageWriter()
        .text("H", { id: 1 })
        .record("heading", { id: 2, anchor: "h" })
        .int(1)
        .u32(1)
        .text("a", { id: 3 })
        .record("link", { id: 4, attributes: { classes: ["own"] } })
        .u8(2)
        .string("r")
        .bool(false)
        .u32(1)
        .text("b", { id: 5 })
        .record("embed", { id: 6 })
        .u8(2)
        .string("h")
        .bool(false)
        .bool(false)
        .u32(1)
        .record("paragraph", { id: 7 })
        .u32(2)
        .record("reference", { id: 8, anchor: "d", attributes: { classes: ["c"] } })
        .string("r")
        .u8(0)
        .string("/u")
        .optional("t", MessageWriter.prototype.string)
        .record("reference", { id: 9 })
        .string("r")
        .u8(0)
        .string("/v")
        .bool(false)
        .root(4, {
            id: 10,
            references: [8, 9],
            labels: [["r", 8]]
        })
        .document();
    const document = decoder(bytes).decode();
    bytes.fill(0);
    const [head, block, first, second] = document.content;
    const [link, image] = block.content;
    assert.deepEqual(link.dest, { kind: "reference", label: "r" });
    assert.equal(link.title, null);
    assert.equal(link.anchor, null);
    assert.deepEqual(link.attributes, { classes: ["own"], records: [] });
    assert.deepEqual(image.dest, { kind: "reference", label: "h" });
    assert.equal(image.title, null);
    assert.deepEqual(
        [first, second].map(({ kind, label, dest, title, anchor }) => [kind, label, dest, title, anchor]),
        [
            ["reference", "r", { kind: "url", value: "/u" }, "t", "d"],
            ["reference", "r", { kind: "url", value: "/v" }, null, null]
        ]
    );
    assert.deepEqual(first.attributes, { classes: ["c"], records: [] });
    assert.deepEqual(document.references, [first, second]);
    assert.equal(document.reference("r"), first);
    assert.equal(document.reference("h"), null);
    assert.equal(head.kind, "heading");
    assert.equal(document.reference("missing"), null);
    assert.ok(!Object.keys(document).includes("references"));
    const dumped = document.dump("");
    assert.match(dumped, /dest=reference\("r"\) title=null children=1/u);
    assert.match(
        dumped,
        /Reference scope=\S+ anchor="d" attributes=\{\.c\} label="r" dest=url\("\/u"\) title="t" children=0/u
    );
    const events = [];
    walk(
        document,
        walkingVisitor((value, phase) => events.push(`${phase}:${value.kind}`))
    );
    assert.deepEqual(events.slice(-6), [
        "exit:paragraph",
        "enter:reference",
        "exit:reference",
        "enter:reference",
        "exit:reference",
        "exit:document"
    ]);
});

test("api: Document lists every Reference and resolves a label to the first one", () => {
    const source = "[x] [Head] [none]\n\n[X]: /first {.a}\n\n[x]: /second\n\n# Head\n\n[head]: /shadow\n";
    const document = Document.parse(source);
    const [block, first, second, head, shadow] = document.content;
    assert.deepEqual(
        document.references.map((node) => [node.label, node.dest.value]),
        [
            ["x", "/first"],
            ["x", "/second"],
            ["head", "/shadow"]
        ]
    );
    assert.deepEqual(document.references, [first, second, shadow]);
    assert.equal(document.reference("x"), first);
    assert.equal(document.reference("head"), shadow);
    assert.equal(head.kind, "heading");
    assert.equal(document.reference("none"), null);
    const [link] = block.content;
    assert.deepEqual(link.dest, { kind: "reference", label: "x" });
    assert.deepEqual(link.attributes, { classes: [], records: [] });
    assert.deepEqual(first.attributes, { classes: ["a"], records: [] });
    assert.equal(Document.parse("# Only\n\n[Only]\n").reference("only"), null);
});

test("ast: every ordered delimiter survives decoding", () => {
    // Branch indexes of OrderedListDelimiter, in the contract's declaration order.
    const list = (delimiter) => {
        const writer = new MessageWriter()
            .text("item")
            .record("paragraph")
            .u32(1)
            .record("listItem")
            .bool(false)
            .u32(1)
            .record("list")
            .u8(1)
            .optional(1, MessageWriter.prototype.int)
            .bool(true)
            .u8(delimiter);
        return decoder(writer.bool(true).u32(1).root(1).document()).decode();
    };
    for (const [delimiter, expected] of [
        [0, "period"],
        [1, "parenthesis"]
    ]) {
        const document = list(delimiter);
        assert.equal(document.content[0].delimiter, expected);
        assert.ok(MarkupDumper.dump(document, "").includes(`delimiter=${expected}`));
    }
});

test("ast: a task status is read from its wire index", () => {
    const bytes = new MessageWriter()
        .text("x")
        .record("paragraph")
        .u32(1)
        .record("listItem")
        .bool(true)
        .u8(2)
        .u32(1)
        .record("list")
        .u8(0)
        .bool(false)
        .bool(false)
        .bool(true)
        .u32(1)
        .root(1)
        .document();
    const document = decoder(bytes).decode();
    bytes.fill(0);
    assert.equal(document.content[0].items[0].status, "question");
    assert.ok(MarkupDumper.dump(document, "").includes("status=question"));
});

test("ast: table groups and columns survive the wire as owned facts", () => {
    const writer = new MessageWriter();
    const row = (...literals) => {
        for (const literal of literals) writer.text(literal).record("tableCell").u32(1);
        writer.record("tableRow").u32(literals.length);
    };
    row("h", "i");
    row("b", "c");
    row("d", "e");
    // Two columns; one head row and two body rows.
    writer.record("table").u32(2).u8(0);
    const bytes = writer.u8(3).u32(1).u32(2).root(1).document();
    const document = decoder(bytes).decode();
    bytes.fill(0);
    const value = document.content[0];
    assert.equal(value.head[0].cells[0].content[0].literal, "h");
    assert.equal(value.content[0].cells[0].content[0].literal, "b");
    assert.equal(value.content[1].cells[1].content[0].literal, "e");
    assert.deepEqual(value.columns, [{ flow: "none" }, { flow: "right" }]);
    assert.ok(!("isHeader" in value.head[0]));
    const visited = [];
    walk(
        value,
        walkingVisitor((node, phase) => {
            if (phase === "enter" && node.kind === "text") visited.push(node.literal);
        })
    );
    assert.deepEqual(visited, ["h", "i", "b", "c", "d", "e"]);
    assert.match(document.dump(value, ""), /columns=\[none,right\] children=3/);
    assert.match(document.dump(value, ""), /TableBody children=2/);
});

test("ast: metadata preserves tags, decimal text, duplicate keys and owned lists", () => {
    // MetadataValue: scalar(0) | list(1); MetadataScalar: null(0) | bool(1) |
    // number(2) | text(3); MetadataListItem: number(0) | text(1).
    const message = (nameScalar) =>
        new MessageWriter()
            .record("metadata")
            .bool(true)
            .u8(0)
            .u8(nameScalar)
            .bool(true)
            .u8(0)
            .u8(1)
            .bool(true)
            .bool(true)
            .u8(0)
            .u8(2)
            .string("9007199254740993")
            .bool(true)
            .u8(0)
            .u8(3)
            .string("中文\nquoted")
            .bool(true)
            .u8(1)
            .u32(0)
            .bool(true)
            .u8(1)
            .u32(2)
            .u8(0)
            .string("1.25")
            .u8(1)
            .string("")
            .bool(false)
            .bool(false)
            .bool(false)
            .bool(false)
            .root(0, { metadata: true })
            .document();
    const bytes = message(0);
    const document = decoder(bytes).decode();
    bytes.fill(0);
    assert.deepEqual(
        [
            document.metadata.name,
            document.metadata.title,
            document.metadata.subtitle,
            document.metadata.time,
            document.metadata.date,
            document.metadata.authors
        ],
        [
            { kind: "scalar", value: { kind: "null" } },
            { kind: "scalar", value: { kind: "bool", value: true } },
            { kind: "scalar", value: { kind: "number", value: "9007199254740993" } },
            { kind: "scalar", value: { kind: "text", value: "中文\nquoted" } },
            { kind: "list", items: [] },
            {
                kind: "list",
                items: [
                    { kind: "number", value: "1.25" },
                    { kind: "text", value: "" }
                ]
            }
        ]
    );
    assert.equal(document.metadata.comment, null);
    assert.equal(document.metadata.keywords, null);
    assert.match(document.dump(""), /subtitle=scalar\(number\("9007199254740993"\)\)/);
    const visited = [];
    walk(
        document,
        walkingVisitor((value, phase) => {
            if (phase === "enter") visited.push(value.kind);
        })
    );
    assert.deepEqual(visited, ["document", "metadata"]);
});

test("ast: dimensions belong to occurrences and universal attributes survive release", () => {
    const bytes = nativeMessage("![a|640x480][r] ![b][r]\n\n[r]: /u\n");
    const document = decoder(bytes).decode();
    bytes.fill(0);
    const images = document.content[0].content.filter((value) => value.kind === "embed");
    assert.deepEqual(
        images.map((value) => value.dest),
        [
            { kind: "reference", label: "r" },
            { kind: "reference", label: "r" }
        ]
    );
    assert.deepEqual(
        images.map((value) => value.dimensions),
        [{ width: 640, height: 480 }, null]
    );
    const source = ':n{#id .a class="a b}c" k=1 k=2}';
    const parsed = Document.parse(source);
    const directive = parsed.content[0].content[0];
    assert.equal(directive.anchor, "id");
    assert.deepEqual(directive.attributes, {
        classes: ["a", "a", "b}c"],
        records: [
            { name: "k", value: "1" },
            { name: "k", value: "2" }
        ]
    });
    assert.ok(parsed.dump(directive, source).includes('attributes={.a .a ."b}c" k="1" k="2"}'));
});

test("ast: cross links retain raw values after native release", () => {
    const bytes = nativeMessage("[[Note]] [[Note|]] ![[#^id|raw *label*]]\n");
    const document = decoder(bytes).decode();
    const links = document.content[0].content.filter((node) => node.kind === "crossLink" || node.kind === "crossEmbed");
    assert.deepEqual(
        links.map((node) => [node.kind, node.dest, node.label]),
        [
            ["crossLink", { kind: "cross", path: "Note", anchor: null }, null],
            ["crossLink", { kind: "cross", path: "Note", anchor: null }, ""],
            ["crossEmbed", { kind: "cross", path: "", anchor: "id" }, "raw *label*"]
        ]
    );
    assert.ok(links.every((node) => !("embedded" in node)));
    assert.ok(!("dimensions" in links[0]));
    assert.equal(links[2].dimensions, null);
    const events = [];
    walk(
        links[2],
        walkingVisitor((node, phase) => events.push(`${phase}:${node.kind}`))
    );
    assert.deepEqual(events, ["enter:crossEmbed", "exit:crossEmbed"]);
    bytes.fill(0);
    assert.equal(links[2].label, "raw *label*");
});

test("ast: Properties keep recognized fields and literal prose after native release", () => {
    const source =
        "---\r\nname: 9007199254740993\r\nnot YAML\r\n...\r\nunknown: ignored\r\n" +
        "comment: *x\r\nname: duplicate\r\nabstract: |\r\n  first\r\n\r\n  second\r\n" +
        "comment: |\r\n  # prose\r\n---\r\nbody\r\n";
    const bytes = nativeMessage(source);
    const document = decoder(bytes).decode();
    bytes.fill(0);
    assert.deepEqual(
        [
            document.metadata.name.value.value,
            document.metadata.abstract.value.value,
            document.metadata.comment.value.value
        ],
        ["9007199254740993", "first\n\nsecond\n", "# prose\n"]
    );
    assert.equal(document.scope(document.content[0], source).start.line, 15);
    assert.equal(document.scope(document.metadata, source).end.line, 14);
    const events = [];
    walk(
        document,
        walkingVisitor((node, phase) => {
            if (phase === "enter") events.push(node.kind);
        })
    );
    assert.deepEqual(events, ["document", "metadata", "paragraph", "text"]);
    const empty = Document.parse("---\nunknown: 1\nfree text\n---").metadata;
    assert.ok(empty);
    assert.ok(
        Object.entries(empty).every(
            ([key, value]) => ["kind", "id", "span", "anchor", "attributes"].includes(key) || value === null
        )
    );
    assert.equal(Document.parse("---\nname: 1\n").metadata, null);
});

test("ast: embed dimensions survive the wire lifetime", () => {
    const bytes = nativeMessage("![[#^id|raw *label*|2147483647x2]]\n");
    const document = decoder(bytes).decode();
    bytes.fill(0);
    const link = document.content[0].content[0];
    assert.equal(link.label, "raw *label*");
    assert.deepEqual(link.dimensions, { width: 2147483647, height: 2 });
    assert.deepEqual(link.dest, { kind: "cross", path: "", anchor: "id" });
});

test("ast: P2 attributes preserve native arrays, ownership, dimensions and occurrence scopes", () => {
    const source =
        "# T ## {#heading}\n\n`x`{.code} [x][r]{#own .same k=2} ![alt|20x30][r]{width=50% height=2in}\n\n[r]: /u {#definition .same k=1 k=1}\n";
    const document = Document.parse(source);
    assert.equal(document.content[0].anchor, "heading");
    const [code, link, image] = document.content[1].content.filter((value) => value.kind !== "text");
    assert.deepEqual(code.attributes.classes, ["code"]);
    assert.equal(code.literal, "x");
    assert.equal(document.scope(code, source).end.column, 10);
    // Each occurrence holds only the attributes it wrote; the definition's
    // stay on its Reference.
    assert.equal(link.anchor, "own");
    assert.deepEqual(link.attributes, { classes: ["same"], records: [{ name: "k", value: "2" }] });
    assert.equal(image.anchor, null);
    assert.deepEqual(image.dimensions, { width: 20, height: 30 });
    assert.deepEqual(image.attributes, {
        classes: [],
        records: [
            { name: "width", value: "50%" },
            { name: "height", value: "2in" }
        ]
    });
    const reference = document.content[2];
    assert.equal(reference.kind, "reference");
    assert.equal(reference.anchor, "definition");
    assert.deepEqual(reference.attributes, {
        classes: ["same"],
        records: [
            { name: "k", value: "1" },
            { name: "k", value: "1" }
        ]
    });
    assert.equal(document.scope(link, source).end.line, 3);
    assert.equal(document.scope(image, source).end.line, 3);
    assert.equal(document.scope(reference, source).start.line, 5);
    assert.ok(Array.isArray(link.attributes.classes));
    assert.ok(document.dump(source).includes('Reference scope=5:1..5:35 anchor="definition"'));
});

test("ast: definition terms and ordered bodies are owned and walk without body wrapper nodes", () => {
    const bytes = nativeMessage(":::box\n*T*\n: one\n:\n\nU\n\n: two\n:::\n");
    const block = decoder(bytes).decode().content[0];
    bytes.fill(0);
    assert.equal(block.name, "box");
    assert.deepEqual(block.attributes.classes, []);
    const list = block.content[0];
    assert.equal(list.kind, "definitionList");
    assert.equal(list.kind, "definitionList");
    const first = list.definitions[0];
    assert.equal(first.kind, "definition");
    assert.equal(first.compact, true);
    assert.equal(first.term[0].content[0].literal, "T");
    assert.equal(first.content[0][0].content[0].literal, "one");
    assert.deepEqual(first.content[1], []);
    assert.equal(list.definitions[1].compact, false);
    const events = [];
    walk(
        list,
        walkingVisitor((node, phase) => events.push(`${phase}:${nodeKindName(node)}`))
    );
    assert.deepEqual(events, [
        "enter:DefinitionList",
        "enter:Definition",
        "enter:Emphasis",
        "enter:Text",
        "exit:Text",
        "exit:Emphasis",
        "enter:Paragraph",
        "enter:Text",
        "exit:Text",
        "exit:Paragraph",
        "exit:Definition",
        "enter:Definition",
        "enter:Text",
        "exit:Text",
        "enter:Paragraph",
        "enter:Text",
        "exit:Text",
        "exit:Paragraph",
        "exit:Definition",
        "exit:DefinitionList"
    ]);
});

test("ast: a definition's term and bodies decode in field order", () => {
    const decode = (writer) => decoder(writer.root(1).document()).decode();
    // Term `T`; two bodies, the first empty and the second holding `b`.
    const definition = decode(
        new MessageWriter()
            .text("T")
            .text("b")
            .record("definition")
            .u32(1)
            .u32(2)
            .u32(0)
            .u32(1)
            .bool(true)
            .record("definitionList")
            .u32(1)
    ).content[0].definitions[0];
    assert.deepEqual(
        definition.content.map((body) => body.map((node) => node.literal)),
        [[], ["b"]]
    );
});

test("api: owned elements are Markup with finite walks and preserved labels", () => {
    const source = "---\ntitle: Example\n---\n[^Label]\n\n[^label]: self [^LABEL]\n";
    const document = Document.parse(source);
    const citation = document.content[0].content[0].citations[0];
    const nodes = [document.metadata, citation, document.footnotes[0]];
    assert.deepEqual(
        nodes.map((node) => node.kind),
        ["metadata", "citation", "footnote"]
    );
    for (const node of nodes) {
        assert.equal(node.anchor, null);
        assert.deepEqual(node.attributes, { classes: [], records: [] });
        assert.equal(document.dump(node, source), MarkupDumper.dump(document, node, source));
        const events = [];
        walk(
            node,
            walkingVisitor((value, phase) => events.push(`${phase}:${value.kind}`))
        );
        assert.equal(events[0], `enter:${node.kind}`);
        assert.equal(events.at(-1), `exit:${node.kind}`);
        assert.equal(events.filter((event) => event.startsWith("enter:")).length, events.length / 2);
    }
    assert.deepEqual(citation.referent, { kind: "footnote", target: { kind: "label", value: "label" } });
    assert.equal(document.footnotes[0].label, "label");
    assert.equal(document.footnote("label"), document.footnotes[0]);
    // An inline note's Footnote is the first node its citation takes.
    const inline = decoder(
        new MessageWriter()
            .text("x")
            .record("footnote")
            .bool(false)
            .u32(1)
            .record("citation")
            .u8(1)
            .u8(1)
            .u32(0)
            .u32(0)
            .record("cite")
            .u32(1)
            .record("paragraph")
            .u32(1)
            .root(1)
            .document()
    ).decode().content[0].content[0].citations[0];
    assert.equal(inline.referent.target.footnote.content[0].literal, "x");
});

test("api: scope queries count columns in the document's unit from the span and the source", () => {
    const scope = (startLine, startColumn, endLine, endColumn) => ({
        start: { line: startLine, column: startColumn },
        end: { line: endLine, column: endColumn }
    });
    const scopes = (source, unit) => {
        const document = Document.parse(source, { unit });
        assert.equal(document.unit, unit);
        const found = [];
        walk(
            document,
            walkingVisitor((node, phase) => {
                if (phase === "enter") found.push([node.kind, document.scope(node, source)]);
            })
        );
        return found;
    };
    // A zero-byte document, and one holding only a line terminator, end at
    // the column before the first.
    for (const unit of ["utf8", "utf16"]) {
        assert.deepEqual(scopes("", unit), [["document", scope(1, 1, 1, 0)]]);
        assert.deepEqual(scopes("\n", unit), [["document", scope(1, 1, 1, 0)]]);
    }
    // `é` is two UTF-8 bytes and one UTF-16 unit; `🚀` is four bytes and two
    // units.
    assert.deepEqual(scopes("é🚀x\n", "utf8"), [
        ["document", scope(1, 1, 1, 7)],
        ["paragraph", scope(1, 1, 1, 7)],
        ["text", scope(1, 1, 1, 7)]
    ]);
    assert.deepEqual(scopes("é🚀x\n", "utf16"), [
        ["document", scope(1, 1, 1, 4)],
        ["paragraph", scope(1, 1, 1, 4)],
        ["text", scope(1, 1, 1, 4)]
    ]);
    // CRLF is one terminator; a lone CR ends a line too.
    const crlf = "a\r\nb 🚀c\r\n\r\n- é\r";
    assert.deepEqual(scopes(crlf, "utf8"), [
        ["document", scope(1, 1, 4, 4)],
        ["paragraph", scope(1, 1, 2, 7)],
        ["text", scope(1, 1, 1, 1)],
        ["softBreak", scope(1, 2, 2, 0)],
        ["text", scope(2, 1, 2, 7)],
        ["list", scope(4, 1, 4, 4)],
        ["listItem", scope(4, 1, 4, 4)],
        ["paragraph", scope(4, 3, 4, 4)],
        ["text", scope(4, 3, 4, 4)]
    ]);
    assert.deepEqual(scopes(crlf, "utf16"), [
        ["document", scope(1, 1, 4, 3)],
        ["paragraph", scope(1, 1, 2, 5)],
        ["text", scope(1, 1, 1, 1)],
        ["softBreak", scope(1, 2, 2, 0)],
        ["text", scope(2, 1, 2, 5)],
        ["list", scope(4, 1, 4, 3)],
        ["listItem", scope(4, 1, 4, 3)],
        ["paragraph", scope(4, 3, 4, 3)],
        ["text", scope(4, 3, 4, 3)]
    ]);
    // The default unit is UTF-16.
    assert.equal(Document.parse("é🚀x\n").unit, "utf16");
});

test("api: a node's scope is its span: from its first own byte to its end", () => {
    const scope = (startLine, startColumn, endLine, endColumn) => ({
        start: { line: startLine, column: startColumn },
        end: { line: endLine, column: endColumn }
    });
    // A paragraph inside a block quote starts past the first `> ` prefix and
    // ends after its last byte; the prefixes inside it are the quote's.
    const source = "> a *b\n> c* d\n";
    const document = Document.parse(source, { unit: "utf8" });
    const [quote] = document.content;
    const [paragraph] = quote.content;
    const [, emphasis] = paragraph.content;
    const c = emphasis.content[2];
    assert.deepEqual(document.span, { start: 0, end: 13 });
    assert.deepEqual(quote.span, { start: 0, end: 13 });
    assert.deepEqual(paragraph.span, { start: 2, end: 13 });
    assert.deepEqual(document.scope(paragraph, source), scope(1, 3, 2, 6));
    assert.deepEqual(emphasis.span, { start: 4, end: 11 });
    assert.deepEqual(c.span, { start: 9, end: 10 });
    assert.deepEqual(document.scope(emphasis, source), scope(1, 5, 2, 4));
    assert.deepEqual(document.scope(c, source), scope(2, 3, 2, 3));
    // A prefix byte inside the paragraph is held by the paragraph's span too;
    // a byte goes to the last node in walk order whose span holds it.
    assert.equal(document.nodeAt({ line: 2, column: 3 }, source), c);
    assert.equal(document.nodeAt({ line: 2, column: 4 }, source), emphasis);
    // A subtree's dump computes each node's scope from its own span, and its
    // levels count from the node.
    assert.equal(
        document.dump(emphasis, source),
        "Emphasis scope=1:5..2:4 anchor=null attributes={} children=3\n" +
            '├── Text scope=1:6..1:6 anchor=null attributes={} literal="b" children=0\n' +
            "├── SoftBreak scope=1:7..2:0 anchor=null attributes={} children=0\n" +
            '└── Text scope=2:3..2:3 anchor=null attributes={} literal="c" children=0\n'
    );
    assert.ok(document.dump(source).includes("Paragraph scope=1:3..2:6 "));
    assert.throws(
        () => document.scope(c, source.slice(0, 9)),
        (error) => error.code === "outOfBounds"
    );

    // A callout's title and content are spans of the source like any other.
    const titled = "> [!note] T *u*\n> body\n";
    const callout = Document.parse(titled, { unit: "utf8" });
    const [note] = callout.content;
    assert.deepEqual(note.span, { start: 0, end: 22 });
    assert.deepEqual(note.title[0].span, { start: 10, end: 12 });
    assert.deepEqual(callout.scope(note.title[1].content[0], titled), scope(1, 14, 1, 14));
    assert.deepEqual(note.content[0].span, { start: 18, end: 22 });
    assert.deepEqual(callout.scope(note.content[0], titled), scope(2, 3, 2, 6));

    // A fence's source ends before its line terminator.
    const fenced = "```\nx\n```\n---\n";
    const blocks = Document.parse(fenced, { unit: "utf8" });
    const [code, rule] = blocks.content;
    assert.deepEqual(code.span, { start: 0, end: 9 });
    assert.deepEqual(rule.span, { start: 10, end: 13 });
    assert.deepEqual(blocks.scope(rule, fenced), scope(4, 1, 4, 3));
});

test("api: a table's rows have the spans of their lines", () => {
    const scope = (line, end) => ({ start: { line, column: 1 }, end: { line, column: end } });
    const source = "| h |\n| - |\n| a |\n| b |\n";
    const document = Document.parse(source, { unit: "utf8" });
    const [table] = document.content;
    const rows = [...table.head, ...table.content];
    assert.deepEqual(
        rows.map((row) => row.span),
        [
            { start: 0, end: 5 },
            { start: 12, end: 17 },
            { start: 18, end: 23 }
        ]
    );
    assert.deepEqual(
        rows.map((row) => document.scope(row, source)),
        [scope(1, 5), scope(3, 5), scope(4, 5)]
    );
    const [last] = table.content[1].cells[0].content;
    assert.deepEqual(document.scope(last, source), { start: { line: 4, column: 3 }, end: { line: 4, column: 3 } });
    assert.equal(document.nodeAt({ line: 4, column: 3 }, source), last);
    assert.ok(document.dump(source).includes("TableBody children=2\n        ├── TableRow scope=3:1..3:5 "));
});

test("api: every node's span lies in the source, and its scope is computed from it", () => {
    const source =
        "# Heading\n\n> Quote *a\n> b*\n\n- [x] task ^[note]\n\n| a | b |\n| - | - |\n| c | d |\n\n" +
        ":::container[Title]{kind=demo}\nBody\n:::\n\n> [!note] T *u*\n> body\n\nTerm\n: body\n";
    const length = Buffer.byteLength(source, "utf8");
    for (const unit of ["utf8", "utf16"]) {
        const document = Document.parse(source, { unit });
        let count = 0;
        walk(
            document,
            walkingVisitor((node, phase) => {
                if (phase !== "enter") return;
                count += 1;
                assert.ok(node.span.start <= node.span.end && node.span.end <= length, node.kind);
                const { start, end } = document.scope(node, source);
                assert.ok(end.line > start.line || end.column >= start.column - 1, node.kind);
            })
        );
        assert.ok(count > 40);
    }
});

test("api: spans take part in value equality", () => {
    const message = (span) =>
        decoder(
            new MessageWriter()
                .text("a", { id: 2, span: [0, 1] })
                .record("paragraph", { id: 3, span })
                .u32(1)
                .root(1, { id: 1, span: [0, 1] })
                .document()
        ).decode();
    const plain = message([0, 1]);
    assert.ok(markupEquals(plain, message([0, 1])));
    assert.equal(markupEquals(plain, message([0, 2])), false);
    assert.equal(markupEquals(plain, message([1, 1])), false);
});

test("api: nodeAt finds the last node in walk order holding the byte at a position", () => {
    const at = (document, source, line, column) => document.nodeAt({ line, column }, source);
    const source = "é🚀x\n";
    const wide = Document.parse(source);
    const text = wide.content[0].content[0];
    assert.equal(at(wide, source, 1, 1), text);
    assert.equal(at(wide, source, 1, 2), text);
    // Between the halves of a surrogate pair: not a scalar boundary.
    assert.equal(at(wide, source, 1, 3), null);
    assert.equal(at(wide, source, 1, 4), text);
    // The terminator is a byte of line 1 that no node holds; past it the
    // position names no byte of the line.
    assert.equal(at(wide, source, 1, 5), null);
    assert.equal(at(wide, source, 1, 6), null);
    assert.equal(at(wide, source, 2, 1), null);
    const narrow = Document.parse(source, { unit: "utf8" });
    const bytes = narrow.content[0].content[0];
    assert.equal(at(narrow, source, 1, 1), bytes);
    assert.equal(at(narrow, source, 1, 2), null);
    assert.equal(at(narrow, source, 1, 3), bytes);
    assert.equal(at(narrow, source, 1, 4), null);
    assert.equal(at(narrow, source, 1, 7), bytes);
    const crlf = "a\r\nb 🚀c\r\n\r\n- é\r";
    const document = Document.parse(crlf);
    const [paragraph, list] = document.content;
    assert.equal(at(document, crlf, 1, 2), paragraph.content[1]);
    assert.equal(at(document, crlf, 1, 3), paragraph.content[1]);
    assert.equal(at(document, crlf, 2, 5), paragraph.content[2]);
    assert.equal(at(document, crlf, 4, 3), list.items[0].content[0].content[0]);
    assert.equal(at(document, crlf, 4, 4), null);
    // A nested inline note is the last node holding its bytes.
    const noted = "a ^[b] c\n";
    const notes = Document.parse(noted);
    assert.equal(at(notes, noted, 1, 3), notes.footnotes[0]);
    assert.equal(at(notes, noted, 1, 5), notes.footnotes[0].content[0]);
});

test("api: markupEquals is deep value equality including ids, keyed by id", () => {
    const source = "# Title\n\n> - a *b* [^n]\n\n[^n]: note ^[inline]\n\n| x |\n| - |\n| y |\n";
    const left = Document.parse(source);
    const right = Document.parse(source);
    assert.notEqual(left, right);
    assert.ok(markupEquals(left, right));
    assert.ok(markupEquals(left, left));
    assert.ok(markupEquals(left.content[1], right.content[1]));
    assert.equal(markupEquals(left.content[0], right.content[1]), false);
    // A difference at the deepest leaf, in a span alone, or in the unit's
    // absence from the contract.
    assert.equal(markupEquals(left, Document.parse(source.replace("*b*", "*c*"))), false);
    assert.equal(markupEquals(Document.parse("# a\n"), Document.parse("#  a\n")), false);
    assert.ok(markupEquals(left, Document.parse(source, { unit: "utf8" })));
    // Ids alone: the same tree with other ids is another value.
    const message = (id) =>
        new MessageWriter().text("t", { id }).record("paragraph", { id: 2 }).u32(1).root(1, { id: 1 });
    assert.ok(markupEquals(decoder(message(3).document()).decode(), decoder(message(3).document()).decode()));
    assert.equal(markupEquals(decoder(message(3).document()).decode(), decoder(message(4).document()).decode()), false);
    // The id is the key: equal nodes have equal ids, so a key finds the
    // equal node in the other document.
    const byId = new Map();
    walk(
        right,
        walkingVisitor((node, phase) => {
            if (phase === "enter") byId.set(node.id, node);
        })
    );
    walk(
        left,
        walkingVisitor((node, phase) => {
            if (phase === "enter") assert.ok(markupEquals(node, byId.get(node.id)));
        })
    );
});

test("robustness: deep dumps run with a bounded JavaScript call stack", () => {
    const module = new URL("../dist/index.js", import.meta.url).href;
    const script = `
        import assert from "node:assert/strict";
        import { Document } from ${JSON.stringify(module)};
        const depth = 512;
        const source = "- ".repeat(depth) + "leaf\\n";
        const lines = Document.parse(source).dump(source).trimEnd().split("\\n");
        assert.equal(lines.length, depth * 2 + 3);
        assert.ok(lines[0].startsWith("Document "));
        assert.ok(lines.at(-1).includes('literal="leaf"'));
        assert.ok(lines.at(-1).startsWith("    ".repeat(depth * 2 + 1) + "└── "));
    `;
    const result = spawnSync(process.execPath, ["--stack_size=128", "--input-type=module", "-e", script], {
        encoding: "utf8"
    });
    assert.equal(result.status, 0, result.stderr);
});

test("robustness: deep trees are released, compared, walked and queried with a small fixed stack", () => {
    // Nothing follows tree edges by recursion: a regression overflows this
    // stack deterministically at these depths.
    const module = new URL("../dist/index.js", import.meta.url).href;
    const script = `
        import assert from "node:assert/strict";
        import { Document, markupEquals, walk } from ${JSON.stringify(module)};
        for (const depth of [30_000, 65_536]) {
            const source = "- ".repeat(depth) + "leaf\\n";
            const deepest = (document) => {
                let list = document.content[0];
                for (let level = 1; level < depth; level += 1) list = list.items[0].content[0];
                return list;
            };
            // A view keeps the deepest list while its document is released.
            let document = Document.parse(source);
            const released = new WeakRef(document);
            const view = deepest(document);
            document = null;
            await new Promise((resolve) => setTimeout(resolve, 0));
            globalThis.gc();
            assert.equal(released.deref(), undefined);
            assert.equal(view.items[0].content[0].content[0].literal, "leaf");

            const left = Document.parse(source);
            assert.ok(markupEquals(left, Document.parse(source)));
            assert.equal(markupEquals(left, Document.parse("- ".repeat(depth) + "lead\\n")), false);

            let entered = 0;
            let exited = 0;
            const count = (_node, phase) => {
                if (phase === "enter") entered += 1;
                else exited += 1;
            };
            walk(left, new Proxy({}, { get: () => count }));
            assert.equal(entered, depth * 2 + 3);
            assert.equal(exited, entered);

            const leaf = deepest(left).items[0].content[0].content[0];
            const column = depth * 2 + 1;
            const scope = { start: { line: 1, column }, end: { line: 1, column: column + 3 } };
            assert.deepEqual(left.scope(leaf, source), scope);
            assert.equal(left.nodeAt({ line: 1, column }, source), leaf);
            assert.equal(
                left.dump(leaf, source),
                \`Text scope=1:\${column}..1:\${column + 3} anchor=null attributes={} literal="leaf" children=0\\n\`
            );
        }
    `;
    const result = spawnSync(
        process.execPath,
        ["--stack_size=128", "--expose-gc", "--input-type=module", "-e", script],
        {
            encoding: "utf8"
        }
    );
    assert.equal(result.status, 0, result.stderr);
});

test("api: session incremental UTF-16 and UTF-8 edits match Document.parse and report diffs and error codes", () => {
    const initial = "# 🦀 Head\n\nSee [ref].\n\n[ref]: /v1\n";
    const session = Session.open(initial);
    assert.equal(session.unit, "utf16");
    assert.equal(session.revision, 1);
    assert.equal(session.text(), initial);
    assert.ok(markupEquals(session.document(), Document.parse(initial)));

    // Mid-surrogate offset (offset 3 splits `🦀` at UTF-16 2..4) fails without mutating revision or text.
    assert.throws(
        () => session.applyEdits([{ start: 3, end: 3, text: "!" }]),
        (error) => error instanceof MarkdownCoreError && error.code === "outOfBounds"
    );
    assert.throws(
        () => session.applyEdits([{ start: 0, end: 0, text: "x" }], { baseRevision: 99 }),
        (error) => error instanceof MarkdownCoreError && error.code === "staleRevision"
    );
    assert.throws(
        () =>
            session.applyEdits([
                { start: 0, end: 2, text: "a" },
                { start: 1, end: 2, text: "b" }
            ]),
        (error) => error instanceof MarkdownCoreError && error.code === "invalidEdit"
    );
    assert.equal(session.revision, 1);

    // Replace `🦀` (UTF-16 2..4) with ` Rocket` and update `[ref]` URL in a subsequent step.
    const diff1 = session.applyEdits([{ start: 2, end: 4, text: "Rocket" }]);
    assert.equal(diff1.baseRevision, 1);
    assert.equal(diff1.newRevision, 2);
    // Offsets are in the session's unit: UTF-16 here, before and after.
    assert.deepEqual(diff1.textEdits, [{ oldRange: { start: 2, end: 4 }, newRange: { start: 2, end: 8 } }]);
    assert.equal(diff1.tiles.length, 1);
    assert.deepEqual(diff1.tiles[0].before, { start: 0, end: 11 });
    assert.deepEqual(diff1.tiles[0].after, { start: 0, end: 15 });
    assert.deepEqual(diff1.tiles[0].touchedParts, [{ start: 0, end: 15 }]);
    assert.deepEqual(diff1.tiles[0].causes, ["text", "structure"]);
    assert.deepEqual(diff1.containers, []);

    const text2 = session.text();
    const v1Offset = text2.indexOf("/v1");
    const diff2 = session.applyEdits([{ start: v1Offset, end: v1Offset + 3, text: "/v2" }], { baseRevision: 2 });
    assert.equal(diff2.newRevision, 3);
    // The definition's tile changed; the tile of the link that names it is
    // listed for the reference alone.
    assert.deepEqual(
        diff2.tiles.map((tile) => tile.causes),
        [["reference"], ["text", "structure"]]
    );
    assert.deepEqual(diff2.tiles[0].after, diff2.tiles[0].before);

    const materialized = session.document();
    const expected = Document.parse(session.text());
    assert.ok(markupEquals(materialized, expected));
    assert.deepEqual(materialized.reference("ref")?.dest, { kind: "url", value: "/v2" });

    session.close();
    session.close();
    assert.throws(
        () => session.document(),
        (error) => error instanceof MarkdownCoreError && error.code === "sessionClosed"
    );

    // Explicit UTF-8 unit session.
    const utf8Session = new Session("猫\n\ntail", { unit: "utf8" });
    assert.equal(utf8Session.unit, "utf8");
    const utf8Diff = utf8Session.applyEdits([{ start: 0, end: 3, text: "dog" }]);
    assert.equal(utf8Diff.newRevision, 2);
    assert.equal(utf8Session.text(), "dog\n\ntail");
    assert.ok(markupEquals(utf8Session.document(), Document.parse("dog\n\ntail", { unit: "utf8" })));
    utf8Session.close();
});

test("api: session container-interior edits list one tile, and O(1) container delta when a list turns loose", () => {
    const lines = ["> [!NOTE] Container"];
    for (let i = 0; i < 200; i++) {
        lines.push(`> - item ${String(i).padStart(3, "0")}`);
    }
    const initial = `${lines.join("\n")}\n`;
    const session = Session.open(initial);

    // 1. Edit list item 100 inside the callout: its tile alone is listed.
    const target = "> - item 100";
    const itemStart = initial.indexOf(target);
    const diff1 = session.applyEdits([
        { start: itemStart, end: itemStart + target.length, text: "> - item 100 updated" }
    ]);
    assert.equal(diff1.tiles.length, 1);
    assert.ok(diff1.tiles[0].after.end - diff1.tiles[0].after.start < 40);
    assert.deepEqual(diff1.tiles[0].causes, ["text", "structure"]);
    assert.deepEqual(diff1.containers, []);
    assert.ok(markupEquals(session.document(), Document.parse(session.text())));

    // 2. Insert a quoted blank line after item 100: the list turns loose via an O(1) ContainerDelta.
    const afterLine = session.text().indexOf("\n", itemStart) + 1;
    const diff2 = session.applyEdits([{ start: afterLine, end: afterLine, text: ">\n" }]);
    assert.ok(diff2.tiles.length <= 2);
    assert.equal(diff2.containers.length, 1);
    assert.equal(diff2.containers[0].depth, 1);
    assert.deepEqual(diff2.containers[0].alteredFields, ["tight"]);
    assert.ok(markupEquals(session.document(), Document.parse(session.text())));

    session.close();
});

test("api: session table rows, fenced code lines, and nested lists list one tile, and O(1) container delta when table columns change", () => {
    const tblLines = ["| Key | Value |", "| :- | -: |"];
    for (let i = 0; i < 200; i++) {
        tblLines.push(`| k${String(i).padStart(3, "0")} | ${i} |`);
    }
    const tblDoc = `${tblLines.join("\n")}\n`;
    const tblSession = Session.open(tblDoc);

    const rowTarget = "| k100 | 100 |";
    const rowStart = tblDoc.indexOf(rowTarget);
    const tblDiff1 = tblSession.applyEdits([
        { start: rowStart, end: rowStart + rowTarget.length, text: "| k100 | 999 |" }
    ]);
    assert.equal(tblDiff1.tiles.length, 1);
    assert.ok(tblDiff1.tiles[0].after.end - tblDiff1.tiles[0].after.start < 32);
    assert.deepEqual(tblDiff1.tiles[0].causes, ["text", "structure"]);
    assert.deepEqual(tblDiff1.containers, []);
    assert.ok(markupEquals(tblSession.document(), Document.parse(tblSession.text())));

    const alignTarget = "| :- | -: |";
    const alignStart = tblSession.text().indexOf(alignTarget);
    const tblDiff2 = tblSession.applyEdits([
        { start: alignStart, end: alignStart + alignTarget.length, text: "| -: | :- |" }
    ]);
    // Only the edited delimiter tile is listed, plus one O(1) ContainerDelta for `columns`.
    assert.equal(tblDiff2.tiles.length, 1);
    assert.equal(tblDiff2.containers.length, 1);
    assert.equal(tblDiff2.containers[0].depth, 0);
    assert.deepEqual(tblDiff2.containers[0].alteredFields, ["columns"]);
    assert.ok(markupEquals(tblSession.document(), Document.parse(tblSession.text())));
    tblSession.close();

    const codeLines = ["```rust"];
    for (let i = 0; i < 200; i++) {
        codeLines.push(`let v_${String(i).padStart(3, "0")} = ${i};`);
    }
    codeLines.push("```");
    const codeDoc = `${codeLines.join("\n")}\n`;
    const codeSession = Session.open(codeDoc);
    const codeTarget = "let v_100 = 100;";
    const codeStart = codeDoc.indexOf(codeTarget);
    const codeDiff = codeSession.applyEdits([
        { start: codeStart, end: codeStart + codeTarget.length, text: "let v_100 = 777;" }
    ]);
    // A line of a fenced block is a tile, and it alone is listed.
    assert.equal(codeDiff.tiles.length, 1);
    assert.ok(codeDiff.tiles[0].after.end - codeDiff.tiles[0].after.start < 32);
    assert.deepEqual(codeDiff.tiles[0].causes, ["text", "structure"]);
    assert.ok(markupEquals(codeSession.document(), Document.parse(codeSession.text())));
    codeSession.close();
});

/** The refusal a session reports for `profile`, or `null` when it takes it. */
function refusalOf(profile) {
    try {
        new Session("a *b*\n", { profile }).close();
        return null;
    } catch (error) {
        assert.ok(error instanceof MarkdownCoreError);
        assert.equal(error.code, "invalidProfile");
        return error.refusal;
    }
}

test("api: a profile is a base plus and minus features, and each feature reads as text without it", () => {
    const source = "==m== ~~s~~ **Note:**text\n\n| a |\n| - |\n";
    const kindsOf = (profile) => {
        const session = new Session(source, { profile });
        const kinds = new Set();
        walk(
            session.document(),
            walkingVisitor((node) => kinds.add(node.kind))
        );
        session.close();
        return kinds;
    };
    const core = kindsOf(Profile.core);
    for (const kind of ["mark", "strikethrough", "strong", "table"]) assert.ok(core.has(kind), kind);
    assert.deepEqual(kindsOf(undefined), core);
    const strict = kindsOf(Profile.commonMark);
    for (const kind of ["mark", "strikethrough", "strong", "table"]) assert.ok(!strict.has(kind), kind);
    const chosen = kindsOf(Profile.commonMark.enabling("tables", "looseFlanks"));
    assert.ok(chosen.has("table") && chosen.has("strong") && !chosen.has("mark"));
    const less = kindsOf(Profile.core.disabling("marks").disabling("tables"));
    assert.ok(!less.has("mark") && !less.has("table") && less.has("strikethrough"));
    // A profile is a value.
    assert.deepEqual(Profile.core.enable, []);
    assert.deepEqual(Profile.core.disabling("marks", "marks").disable, ["marks"]);
    assert.equal(Profile.commonMark.base, "commonMark");
});

test("errors: each refused profile names its refusal and its features", () => {
    const features = featureNames.slice(1);
    assert.equal(features.length, 23);
    const requires = (feature) => featureRequires[feature] ?? [];
    // The outcome the rule gives: a feature on both lists is contradicted,
    // and a feature left on without one it requires is refused.
    const expected = (base, enable, disable) => {
        const both = features.find((feature) => enable.includes(feature) && disable.includes(feature));
        if (both) return { kind: "contradictedFeature", feature: both };
        const left = features.filter(
            (feature) => (base === "core" || enable.includes(feature)) && !disable.includes(feature)
        );
        for (const feature of left) {
            const absent = requires(feature).find((required) => !left.includes(required));
            if (absent) return { kind: "absentFeature", feature, absent };
        }
        return null;
    };
    let refused = 0;
    for (const base of ["core", "commonMark"]) {
        const start = base === "core" ? Profile.core : Profile.commonMark;
        const check = (enable, disable) => {
            const found = refusalOf(start.enabling(...enable).disabling(...disable));
            assert.deepEqual(found, expected(base, enable, disable), `${base} + ${enable} - ${disable}`);
            refused += found ? 1 : 0;
        };
        for (const feature of features) {
            check([feature], []);
            check([], [feature]);
            check([feature], [feature]);
            for (const required of requires(feature)) {
                check([feature], [required]);
                check([feature, required], []);
                check([], [feature, required]);
                check([required], [feature]);
            }
        }
    }
    assert.ok(refused > 2 * features.length);
    assert.deepEqual(refusalOf(Profile.commonMark.enabling("spans")), {
        kind: "absentFeature",
        feature: "spans",
        absent: "attributes"
    });
    // A switch to a refused profile fails the same way and leaves the session as it was.
    const session = new Session("==m==\n");
    assert.throws(
        () => session.setProfile(Profile.core.disabling("attributes")),
        (error) =>
            error instanceof MarkdownCoreError &&
            error.code === "invalidProfile" &&
            error.refusal.kind === "absentFeature" &&
            error.refusal.feature === "spans" &&
            error.refusal.absent === "attributes"
    );
    assert.equal(session.revision, 1);
    const diff = session.setProfile(Profile.commonMark);
    assert.equal(diff.newRevision, 2);
    assert.ok(diff.tiles.length > 0);
    assert.equal(session.document().content[0].content[0].kind, "text");
    assert.deepEqual(session.setProfile(Profile.commonMark).tiles, []);
    assert.throws(
        () => session.setProfile(Profile.core, { baseRevision: 1 }),
        (error) => error instanceof MarkdownCoreError && error.code === "staleRevision"
    );
    session.close();
});

test("api: the lines of a paragraph and of a setext heading name the block they are lines of", () => {
    const session = new Session("one\ntwo\n\nhead\nmore\n===\n");
    const held = session.snapshot();
    const paths = [];
    for (let tile = 0; tile < held.tileCount; tile += 1) {
        const { path } = held.tileNodes(tile);
        paths.push(path.map(({ shell, opener }) => [shell.kind, shell.level ?? null, opener !== null]));
        // The node of a head holds no node and tells no place.
        for (const { shell, slot, closed } of path) {
            assert.deepEqual([shell.content, shell.span.start, shell.span.end, slot, closed], [[], 0, 0, 0, true]);
        }
    }
    assert.deepEqual(paths, [
        [["paragraph", null, true]],
        [["paragraph", null, false]],
        [["heading", 1, true]],
        [["heading", 1, false]]
    ]);
    session.close();
});

test("api: a part of a wide row of a table is read alone", () => {
    const row = (cell) => `${cell.repeat(700)}|\n`;
    const session = new Session(row("|h") + row("|-") + row("|c"));
    const held = session.snapshot();
    assert.equal(held.tileCount, 3);
    const parts = [];
    for (let tile = 0; tile < held.tileCount; tile += 1) {
        const whole = held.tileNodes(tile);
        assert.deepEqual(
            whole.path.map((head) => head.shell.kind),
            ["table"]
        );
        assert.deepEqual(held.tileNodesIn(tile, whole.bounds), whole);
        assert.deepEqual(held.tileTokensIn(tile, whole.bounds), held.tileTokens(tile));
        const tokens = [];
        for (let at = whole.bounds.start; at < whole.bounds.end;) {
            const { bounds, path, nodes } = held.tileNodesIn(tile, { start: at, end: at });
            assert.equal(bounds.start, at);
            const [table, part] = path;
            assert.equal(table.shell.columns.length, 0);
            const row = part ? [part.shell.kind, table.slot] : null;
            parts.push([row, nodes.length]);
            tokens.push(...held.tileTokensIn(tile, bounds).map((token) => token.bounds));
            at = bounds.end;
        }
        // The tokens of the parts are those of the tile.
        assert.deepEqual(
            tokens,
            held.tileTokens(tile).map((token) => token.bounds)
        );
        const outside = (error) => error instanceof MarkdownCoreError && error.code === "outOfBounds";
        const past = { start: whole.bounds.start, end: whole.bounds.end + 1 };
        assert.throws(() => held.tileNodesIn(tile, past), outside);
        assert.throws(() => held.tileTokensIn(tile, { start: -1, end: 0 }), outside);
    }
    assert.ok(
        parts.some(([row, count]) => row !== null && row[0] === "tableRow" && row[1] === 0 && count > 0 && count < 700)
    );
    assert.ok(
        parts.some(([row, count]) => row !== null && row[0] === "tableRow" && row[1] === 1 && count > 0 && count < 700)
    );
    session.close();
});

/** UTF-16 code units of `source` before UTF-8 byte `at`. */
function wideOffset(source, at) {
    return new TextDecoder().decode(new TextEncoder().encode(source).subarray(0, at)).length;
}

test("unicode: a snapshot's tiles, tokens and nodes are counted in the session's unit", () => {
    const source =
        "# 🦀 猫 *Head* 𝒳\n\n> [!note] 🦀 Title\n> See 𝒳 [ref] é and **猫**.\n>\n> ```rs\n> let 🦀 = 1;\n>\n> more 𝒳\n> ```\n\n" +
        "- 🦀 one\n  - 猫 `two` 𝒳\n- [x] three\n\n| 🦀 | b |\n| - | - |\n| 猫 | 𝒳 |\n\n[ref]: /𝒳\n";
    const bytes = new TextEncoder().encode(source);
    const wide = new Session(source, { unit: "utf16" });
    const narrow = new Session(source, { unit: "utf8" });
    const held = wide.snapshot();
    const exact = narrow.snapshot();
    assert.ok(held instanceof Snapshot);
    assert.equal(held.unit, "utf16");
    assert.equal(held.revision, 1);
    assert.equal(held.text(), source);
    assert.equal(held.tileCount, exact.tileCount);
    assert.ok(held.tileCount > 6);
    const convert = (bounds) => ({ start: wideOffset(source, bounds.start), end: wideOffset(source, bounds.end) });
    const collect = (list) => {
        const found = [];
        for (const node of list) {
            walk(
                node,
                walkingVisitor((each, phase) => {
                    if (phase === "enter") found.push(each);
                })
            );
        }
        return found;
    };
    // The nodes of the document, by what each is and where.
    const document = held.document();
    const whole = new Map(
        collect(document.content).map((node) => [`${node.kind} ${node.span.start} ${node.span.end}`, node])
    );
    let scoped = 0;
    let at = 0;
    let marks = 0;
    let heads = 0;
    let pieces = 0;
    for (let tile = 0; tile < held.tileCount; tile += 1) {
        const tokens = held.tileTokens(tile);
        const byteTokens = exact.tileTokens(tile);
        assert.equal(tokens.length, byteTokens.length);
        tokens.forEach((token, index) => {
            // The tokens partition the text, and each offset is the UTF-16
            // count of the byte offset the UTF-8 session gives.
            assert.equal(token.bounds.start, at);
            assert.ok(token.bounds.end > at);
            at = token.bounds.end;
            assert.deepEqual(token.bounds, convert(byteTokens[index].bounds));
            assert.deepEqual({ ...token, bounds: null }, { ...byteTokens[index], bounds: null });
            assert.equal(token.mark !== null, token.class === "delimiter");
            if (token.mark?.state === "paired" && token.mark.partner) {
                marks += 1;
                const partner = held.partnerOf(tile, index);
                assert.ok(partner);
                assert.deepEqual(held.partnerOf(partner.tile, partner.token), { tile, token: index });
            }
        });
        const nodes = held.tileNodes(tile);
        const byteNodes = exact.tileNodes(tile);
        assert.deepEqual(nodes.bounds, convert(byteNodes.bounds));
        assert.equal(nodes.bounds.end, at);
        assert.equal(held.tileAt(nodes.bounds.start), tile);
        assert.ok(nodes.path.reduce((sum, head) => sum + (head.opener?.headNodes ?? 0), 0) <= nodes.nodes.length);
        assert.equal(nodes.path.length, byteNodes.path.length);
        nodes.path.forEach((head, depth) => {
            heads += 1;
            const other = byteNodes.path[depth];
            assert.deepEqual([head.shell.kind, head.slot, head.closed], [other.shell.kind, other.slot, other.closed]);
            assert.deepEqual(head.shell.span, other.shell.span);
            if (head.opener) assert.deepEqual(head.opener.bounds, convert(byteNodes.path[depth].opener.bounds));
            const whole = held.containerBounds(tile, depth);
            assert.deepEqual(whole, convert(exact.containerBounds(tile, depth)));
            assert.ok(whole.start <= nodes.bounds.start || head.opener);
        });
        assert.equal(held.containerBounds(tile, nodes.path.length), null);
        if (nodes.piece) {
            pieces += 1;
            assert.deepEqual(nodes.piece.bounds, convert(byteNodes.piece.bounds));
            assert.equal(nodes.piece.literal, byteNodes.piece.literal);
        }
        // The span of a node is a range of the UTF-8 source in each unit,
        // as it is in a document: the nodes are the same, the document
        // tells the scope of each, and `unitAt` gives a span in the unit.
        assert.deepEqual(nodes.nodes, byteNodes.nodes);
        for (const node of collect(nodes.nodes)) {
            assert.deepEqual(
                { start: held.unitAt(node.span.start), end: held.unitAt(node.span.end) },
                convert(node.span),
                node.kind
            );
            const same = whole.get(`${node.kind} ${node.span.start} ${node.span.end}`);
            if (same) {
                scoped += 1;
                assert.deepEqual(document.scope(node, source), document.scope(same, source));
            }
        }
    }
    assert.equal(at, source.length);
    assert.ok(scoped > 10, `${scoped}`);
    assert.equal(held.unitAt(bytes.length), source.length);
    assert.equal(held.unitAt(bytes.length + 1), null);
    assert.equal(held.unitAt(bytes.indexOf(0xf0) + 1), null);
    assert.equal(exact.unitAt(bytes.length), bytes.length);
    assert.ok(marks > 0 && heads > 0 && pieces > 0);
    assert.equal(held.tileAt(source.length), held.tileCount - 1);
    assert.equal(held.tileAt(source.length + 1), null);
    assert.equal(exact.tileAt(bytes.length), held.tileCount - 1);
    // Inside a surrogate pair is at no character.
    assert.equal(held.tileAt(source.indexOf("🦀") + 1), null);
    assert.throws(
        () => held.tileTokens(held.tileCount),
        (error) => error instanceof MarkdownCoreError && error.code === "outOfBounds"
    );
    assert.throws(
        () => held.tileNodes(-1),
        (error) => error instanceof MarkdownCoreError && error.code === "outOfBounds"
    );
    for (const each of [wide, narrow]) each.close();
    for (const each of [held, exact]) each.close();
});

test("ownership: a held snapshot stays as it was while its session is edited and after it is closed", () => {
    const session = new Session("# one\n\n- a\n- b\n");
    const held = session.snapshot();
    const read = (snapshot) => {
        const tiles = [];
        for (let tile = 0; tile < snapshot.tileCount; tile += 1) {
            tiles.push(snapshot.tileTokens(tile), snapshot.tileNodes(tile));
        }
        return JSON.stringify([snapshot.revision, snapshot.text(), snapshot.document().dump(snapshot.text()), tiles]);
    };
    const was = read(held);
    const diff = session.applyEdits([{ start: 0, end: 0, text: "new\n\n" }]);
    assert.equal(read(held), was);
    const next = session.snapshot();
    assert.equal(next.revision, 2);
    assert.notEqual(read(next), was);
    // A diff's owner names a tile of the new revision, and of the old one
    // where the tile was there.
    for (const tile of diff.tiles) {
        assert.equal(next.tileOf(tile.owner) !== null, tile.after !== null);
        assert.equal(held.tileOf(tile.owner) !== null, tile.before !== null);
        if (tile.after) assert.equal(next.tileAt(tile.after.start), next.tileOf(tile.owner));
    }
    session.close();
    assert.equal(read(held), was);
    held.close();
    held.close();
    assert.throws(
        () => held.text(),
        (error) => error instanceof MarkdownCoreError && error.code === "sessionClosed"
    );
    assert.throws(
        () => session.snapshot(),
        (error) => error instanceof MarkdownCoreError && error.code === "sessionClosed"
    );
    assert.equal(next.text(), "new\n\n# one\n\n- a\n- b\n");
    next.close();
});

test("robustness: held snapshots equal fresh parses across 10,000 edits and in other instances", async () => {
    const pieces = [
        "# h\n",
        "- a\n",
        "> q\n",
        "*e* ",
        "`c` ",
        "\n",
        "[l](u) ",
        "| t |\n| - |\n",
        "```\n",
        "猫",
        "🦀",
        "1. n\n"
    ];
    let state = 7;
    const random = (limit) => {
        state = (Math.imul(state, 1103515245) + 12345) >>> 0;
        return (state >>> 8) % limit;
    };
    const session = new Session("# start\n\ntext\n");
    let text = session.text();
    const held = [];
    const fresh = (snapshot) => {
        const source = snapshot.text();
        assert.equal(snapshot.document().dump(source), Document.parse(source).dump(source));
        return source;
    };
    let commits = 0;
    for (let step = 0; commits < 10000; step += 1) {
        // Edits at UTF-16 offsets that split no surrogate pair.
        let start = random(text.length + 1);
        if (start > 0 && start < text.length && text.charCodeAt(start) >= 0xdc00 && text.charCodeAt(start) <= 0xdfff) {
            start -= 1;
        }
        let end = start;
        if (text.length > 400 || random(3) === 0) {
            end = Math.min(text.length, start + random(12));
            if (end < text.length && text.charCodeAt(end) >= 0xdc00 && text.charCodeAt(end) <= 0xdfff) end += 1;
        }
        const insert = random(4) === 0 ? "" : pieces[random(pieces.length)];
        const diff = session.applyEdits([{ start, end, text: insert }]);
        commits += diff.newRevision - diff.baseRevision;
        text = text.slice(0, start) + insert + text.slice(end);
        if (step % 25 === 0) {
            const snapshot = session.snapshot();
            held.push([snapshot, text, snapshot.revision]);
        }
        if (held.length === 8) {
            // Each held revision reads as it did when it was taken, some
            // 200 edits later.
            for (const [snapshot, source, revision] of held) {
                assert.equal(snapshot.revision, revision);
                assert.equal(fresh(snapshot), source);
                let at = 0;
                for (let tile = 0; tile < snapshot.tileCount; tile += 1) {
                    for (const token of snapshot.tileTokens(tile)) {
                        assert.equal(token.bounds.start, at);
                        at = token.bounds.end;
                    }
                }
                assert.equal(at, source.length);
            }
            for (const [snapshot] of held.splice(0, 7)) snapshot.close();
        }
    }
    assert.equal(session.text(), text);
    assert.equal(session.revision, commits + 1);
    assert.equal(commits, 10000);
    // Another instance, with its own memory, reads the held text the same.
    const [snapshot, source] = held[0];
    const dump = snapshot.document().dump(source);
    const module = new URL("../dist/index.js", import.meta.url).href;
    const program = `
        const { parentPort, workerData } = require("node:worker_threads");
        import(workerData.module).then(({ Document, Session }) => {
            const session = new Session(workerData.source);
            const held = session.snapshot();
            session.applyEdits([{ start: 0, end: 0, text: "x" }]);
            parentPort.postMessage([
                Document.parse(workerData.source).dump(workerData.source),
                held.document().dump(workerData.source)
            ]);
        });
    `;
    const answers = await Promise.all(
        [0, 1].map(
            () =>
                new Promise((resolve, reject) => {
                    const worker = new Worker(program, { eval: true, workerData: { module, source } });
                    worker.once("message", resolve);
                    worker.once("error", reject);
                })
        )
    );
    for (const answer of answers) assert.deepEqual(answer, [dump, dump]);
    snapshot.close();
    session.close();
});

test("api: snapshot tableColumns, partTableColumns, and cellColumnAt read table alignments on demand", () => {
    const flows = ["none", "left", "center", "right"];
    const header = "|" + Array.from({ length: 160 }, (_, i) => ` 🦀${i} |`).join("");
    const delim =
        "|" + Array.from({ length: 160 }, (_, i) => [" --- |", " :--- |", " :---: |", " ---: |"][i % 4]).join("");
    const body = "|" + Array.from({ length: 160 }, (_, i) => ` c${i} |`).join("");
    const source = `# Intro\n\n${header}\n${delim}\n${body}\n`;
    const expected = Array.from({ length: 160 }, (_, i) => ({ flow: flows[i % 4] }));

    const session = new Session(source);
    const held = session.snapshot();
    assert.equal(held.tableColumns(0), null);
    assert.equal(held.partTableColumns(0, { start: 0, end: 1 }), null);
    assert.equal(held.cellColumnAt(0, 0), null);

    let sawSubPart = false;
    let sawColumn = false;
    for (let tile = 1; tile < held.tileCount; tile += 1) {
        const cols = held.tableColumns(tile);
        if (!cols) continue;
        assert.deepEqual(cols, expected);
        const whole = held.tileNodes(tile);
        let at = whole.bounds.start;
        while (at < whole.bounds.end) {
            const part = held.tileNodesIn(tile, { start: at, end: at });
            const partCols = held.partTableColumns(tile, part.bounds);
            assert.ok(partCols);
            if (partCols.columns.length < expected.length) sawSubPart = true;
            assert.deepEqual(
                partCols.columns,
                expected.slice(partCols.startColumn, partCols.startColumn + partCols.columns.length)
            );
            const colAt = held.cellColumnAt(tile, at + 2);
            if (colAt !== null) {
                sawColumn = true;
                assert.ok(colAt >= partCols.startColumn && colAt < partCols.startColumn + partCols.columns.length);
            }
            at = part.bounds.end;
        }
    }
    assert.ok(sawSubPart);
    assert.ok(sawColumn);
    assert.throws(
        () => held.tableColumns(held.tileCount),
        (err) => err instanceof MarkdownCoreError && err.code === "outOfBounds"
    );
    assert.throws(
        () => held.partTableColumns(0, { start: 5, end: 2 }),
        (err) => err instanceof MarkdownCoreError && err.code === "outOfBounds"
    );
    held.close();
    assert.throws(
        () => held.tableColumns(0),
        (err) => err instanceof MarkdownCoreError && err.code === "sessionClosed"
    );
    session.close();

    const splitSession = new Session(`| ${"a".repeat(1100)} | x |\n|:---|---:|\n`);
    const splitSnap = splitSession.snapshot();
    assert.equal(splitSnap.cellColumnAt(0, 0), null);
    assert.equal(splitSnap.cellColumnAt(0, 2), 0);
    assert.equal(splitSnap.cellColumnAt(0, 600), 0);
    assert.equal(splitSnap.cellColumnAt(0, 1102), 0);
    assert.equal(splitSnap.cellColumnAt(0, 1103), null);
    assert.equal(splitSnap.cellColumnAt(0, 1105), 1);
    splitSnap.close();
    splitSession.close();
});
