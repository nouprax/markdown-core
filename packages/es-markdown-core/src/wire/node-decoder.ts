import { Attributes } from "../markup/attributes.js";
import type { Record as AttributeRecord } from "../markup/attributes.js";
import type { Dimensions, Flow } from "../common/constraints.js";
import type { Metadata, MetadataListItem, MetadataScalar, MetadataValue } from "../markup/metadata.js";
import type { MarkupBase } from "../markup/base.js";
import type { DirectiveLabel } from "../markup/directive-label.js";
import type { Citation } from "../markup/cite.js";
import type { Document } from "../markup/document.js";
import type { Footnote } from "../markup/footnote.js";
import type { Reference } from "../markup/reference.js";
import type { ListItem } from "../markup/list.js";
import type { Markup } from "../markup/markup.js";
import type { TableCell, TableColumn, TableRow } from "../markup/table.js";
import type { Definition } from "../markup/definition-list.js";
import { MarkdownCoreError, type ErrorCode, type ProfileRefusal } from "../common/markdown-core-error.js";
import { featureNames, type Feature } from "../feature.js";
import type { ContainerHead, ContainerProps, TileNodes } from "../tiles.js";
import { MarkupDumper } from "../visitor/markup-dumper.js";
import { nodeAt, scopeOf } from "../visitor/document-queries.js";
import type {
    BibMode,
    CitationReferent,
    Destination,
    ListFlavor,
    TaskStatus,
    OrderedListDelimiter,
    Placement,
    Position,
    TextUnit
} from "../markup/values.js";
import { kinds, type NativeKind } from "./kinds.js";

/*
 * The MCB4 reader (docs/architecture/wire-format.md). Records arrive in
 * post-order, so each node is built bottom-up from the nodes already on the
 * stack, without recursion and without another call into WebAssembly. The
 * document's definition tables and its reference label table follow its
 * record. The reader retains no view of the message after decode returns.
 */

/** The byte offset of the u32 message length, after the magic. */
export const lengthOffset = 4;
/** The byte offset of the u8 status, after the message length. */
export const statusOffset = 8;

const flows: readonly Flow[] = ["none", "left", "center", "right"];
const placements: readonly Placement[] = ["embedded", "standalone"];
const bibModes: readonly BibMode[] = ["normal", "authorInText", "suppressAuthor"];
const flavors: readonly ListFlavor[] = ["bullet", "ordered"];
const delimiters: readonly OrderedListDelimiter[] = ["period", "parenthesis"];
const statuses: readonly TaskStatus[] = ["open", "done", "question", "cancelled"];
/** `markdown_core_status` by value; 0, success, is never a failure message's. */
export const errorCodes: { readonly [status: number]: ErrorCode } = {
    1: "allocationFailed",
    2: "outOfBounds",
    3: "kindMismatch",
    4: "staleRevision",
    5: "invalidEdit",
    6: "sessionClosed",
    7: "invalidProfile"
};

/** The error of the failure message whose `u32` status is at `offset` of
 * `view`. A refused profile's status is followed by which refusal it is and
 * the two codes it names. */
export function failure(view: DataView, offset: number): MarkdownCoreError {
    const code = errorCodes[view.getUint32(offset, true)] ?? "kindMismatch";
    if (code !== "invalidProfile" || view.byteLength < offset + 9) return new MarkdownCoreError(code);
    const first = view.getUint16(offset + 5, true);
    const second = view.getUint16(offset + 7, true);
    const feature = (value: number): Feature => featureNames[value] as Feature;
    const refusals: readonly (ProfileRefusal | null)[] = [
        null,
        { kind: "absentFeature", feature: feature(first), absent: feature(second) },
        { kind: "contradictedFeature", feature: feature(first) },
        { kind: "unknownFeature", code: first },
        { kind: "unknownBase", code: first }
    ];
    return new MarkdownCoreError(code, refusals[view.getUint8(offset + 4)] ?? null);
}

/** The document's members that are not contract fields: the decoder adds them
 * once the definition tables are read. */
type DocumentMembers = "unit" | "footnotes" | "references" | "footnote" | "reference" | "scope" | "nodeAt" | "dump";
type MarkupValue = Markup extends infer Node ? (Node extends Document ? Omit<Document, DocumentMembers> : Node) : never;
type Base<Kind extends Markup["kind"]> = MarkupBase<Kind>;
/** A node a definition table or the reference label table names. */
type Target = Footnote | Reference;

export class Decoder {
    private readonly view: DataView;
    private readonly utf8 = new TextDecoder("utf-8", { ignoreBOM: true });
    private offset = 0;
    private readonly stack: Markup[] = [];
    /** Every Footnote and Reference by id, for the definition tables and
     * the reference label table. */
    private readonly definitions = new Map<number, Target>();

    /** `unit` is the text unit of the document the message decodes to. */
    constructor(
        private readonly bytes: Uint8Array,
        private readonly unit: TextUnit
    ) {
        this.view = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
    }

    decode(): Document {
        this.header();
        // A Document is no field's node, so its record is the last one.
        let root = this.record();
        while (root.kind !== "document") {
            this.stack.push(root);
            root = this.record();
        }
        const footnotes = this.table() as Footnote[];
        const references = this.table() as Reference[];
        const labels = this.labels();
        return this.document(root, footnotes, references, labels);
    }

    /** Status 1 is a failure, whose body is its u32 `markdown_core_status`
     * and nothing else, and 0 a document. */
    private header(): void {
        this.offset = statusOffset;
        if (this.u8() === 1) throw failure(this.view, this.offset);
    }

    /**
     * What one tile adds to the document (status 5): its containers, its
     * share of a fenced block, then its nodes, which are
     * the content of the message's `Document`.
     */
    decodeTile(): TileNodes {
        this.header();
        const bounds = this.bounds();
        const path = this.list((): ContainerHead => ({
            props: this.props(),
            anchor: this.optional(() => this.string()),
            attributes: this.attributes(),
            opener: this.optional(() => ({ bounds: this.bounds(), headNodes: this.u32() }))
        }));
        const piece = this.optional(() => ({ bounds: this.bounds(), literal: this.string() }));
        let root = this.record();
        while (root.kind !== "document") {
            this.stack.push(root);
            root = this.record();
        }
        return { bounds, path, nodes: root.content, piece };
    }

    private bounds(): { start: number; end: number } {
        return { start: this.u32(), end: this.u32() };
    }

    /** The fields of a container that are not nodes, as its node's record
     * writes them. */
    private props(): ContainerProps {
        switch (this.branch()) {
            case 0:
                return {
                    kind: "callout",
                    variant: this.optional(() => this.string()),
                    collapsed: this.optional(() => this.bool())
                };
            case 1:
                return {
                    kind: "list",
                    flavor: this.index(flavors),
                    start: this.optional(() => this.int()),
                    delimiter: this.optional(() => this.index(delimiters)),
                    tight: this.bool()
                };
            case 2:
                return { kind: "listItem", status: this.optional(() => this.index(statuses)) };
            case 3:
                return { kind: "table", columns: this.list(() => this.index(flows)) };
            case 4:
                return {
                    kind: "codeBlock",
                    info: this.optional(() => this.string()),
                    language: this.optional(() => this.string()),
                    fenced: this.bool(),
                    closed: this.bool()
                };
            case 5:
                return { kind: "formulaBlock" };
            case 6:
                return { kind: "footnote", label: this.optional(() => this.string()) };
            case 7:
                return { kind: "directiveBlock", name: this.string() };
            case 8:
                return { kind: "definitionList" };
            case 9:
                return { kind: "definition", compact: this.bool(), bodyIndex: this.u32() };
            case 10:
                return { kind: "paragraph" };
            case 11:
                return { kind: "heading", level: this.u8() };
            default:
                return { kind: "tableRow", head: this.bool(), column: this.u32() };
        }
    }

    // ---- Records -----------------------------------------------------------

    private record(): Markup {
        const kind = kinds[this.u8()] as NativeKind;
        const id = this.id();
        const span = { start: this.u32(), end: this.u32() };
        const anchor = this.optional(() => this.string());
        const attributes = this.attributes();
        const node = this.fields(kind, { kind, id, span, anchor, attributes }) as Markup;
        if (node.kind === "footnote" || node.kind === "reference") {
            this.definitions.set(id, node);
        }
        return node;
    }

    /** A kind's fields in the contract's order; node-valued fields read their counts. */
    private fields(kind: NativeKind, base: Base<NativeKind>): MarkupValue {
        switch (kind) {
            case "document": {
                const content = this.count();
                const metadata = this.presence();
                // The metadata walks first, so its record comes first.
                const nodes = this.nodes(content + metadata);
                const meta = nodes.optional(metadata) as Metadata | null;
                return { ...(base as Base<"document">), content: nodes.take(content), metadata: meta };
            }
            case "callout": {
                const variant = this.optional(() => this.string());
                const collapsed = this.optional(() => this.bool());
                const title = this.optional(() => this.count());
                const content = this.count();
                const nodes = this.nodes((title ?? 0) + content);
                return {
                    ...(base as Base<"callout">),
                    variant,
                    collapsed,
                    title: title === null ? null : nodes.take(title),
                    content: nodes.take(content)
                };
            }
            case "paragraph":
            case "emphasis":
            case "strong":
            case "strikethrough":
            case "mark":
            case "insertion":
            case "span":
            case "superscript":
            case "subscript":
            case "directiveLabel":
            case "tableCell": {
                const content = this.count();
                return { ...base, content: this.nodes(content).take(content) } as MarkupValue;
            }
            case "heading": {
                const level = this.int();
                const content = this.count();
                return { ...(base as Base<"heading">), level, content: this.nodes(content).take(content) };
            }
            case "thematicBreak":
            case "softBreak":
            case "lineBreak":
                return base as MarkupValue;
            case "list": {
                const flavor = this.index(flavors);
                const start = this.optional(() => this.int());
                const delimiter = this.optional(() => this.index(delimiters));
                const tight = this.bool();
                const items = this.count();
                return {
                    ...(base as Base<"list">),
                    flavor,
                    start,
                    delimiter,
                    tight,
                    items: this.nodes(items).take(items) as ListItem[]
                };
            }
            case "listItem": {
                const status = this.optional(() => this.index(statuses));
                const content = this.count();
                return {
                    ...(base as Base<"listItem">),
                    status,
                    content: this.nodes(content).take(content)
                };
            }
            case "codeBlock":
                return {
                    ...(base as Base<"codeBlock">),
                    info: this.optional(() => this.string()),
                    language: this.optional(() => this.string()),
                    literal: this.string(),
                    fenced: this.bool(),
                    closed: this.bool()
                };
            case "htmlBlock":
            case "formulaBlock":
            case "text":
            case "code":
            case "html":
            case "comment":
                return { ...base, literal: this.string() } as MarkupValue;
            case "formula":
                return { ...(base as Base<"formula">), mode: this.index(placements), literal: this.string() };
            case "table": {
                const columns = this.list(() => this.column());
                const head = this.count();
                const content = this.count();
                const nodes = this.nodes(head + content);
                return {
                    ...(base as Base<"table">),
                    columns,
                    head: nodes.take(head) as TableRow[],
                    content: nodes.take(content) as TableRow[]
                };
            }
            case "tableRow": {
                const cells = this.count();
                return {
                    ...(base as Base<"tableRow">),
                    cells: this.nodes(cells).take(cells) as TableCell[]
                };
            }
            case "directiveBlock": {
                const name = this.string();
                const label = this.presence();
                const content = this.count();
                const nodes = this.nodes(label + content);
                return {
                    ...(base as Base<"directiveBlock">),
                    name,
                    label: nodes.optional(label) as DirectiveLabel | null,
                    content: nodes.take(content)
                };
            }
            case "directive": {
                const name = this.string();
                const label = this.presence();
                return {
                    ...(base as Base<"directive">),
                    name,
                    label: this.nodes(label).optional(label) as DirectiveLabel | null
                };
            }
            case "crossLink":
                return {
                    ...(base as Base<"crossLink">),
                    dest: this.destination(),
                    label: this.optional(() => this.string())
                };
            case "crossEmbed":
                return {
                    ...(base as Base<"crossEmbed">),
                    dest: this.destination(),
                    label: this.optional(() => this.string()),
                    dimensions: this.optional(() => this.dimensions())
                };
            case "link": {
                const dest = this.destination();
                const title = this.optional(() => this.string());
                const content = this.count();
                return { ...(base as Base<"link">), dest, title, content: this.nodes(content).take(content) };
            }
            case "embed": {
                const dest = this.destination();
                const title = this.optional(() => this.string());
                const dimensions = this.optional(() => this.dimensions());
                const content = this.count();
                return {
                    ...(base as Base<"embed">),
                    dest,
                    title,
                    dimensions,
                    content: this.nodes(content).take(content)
                };
            }
            case "reference":
                return {
                    ...(base as Base<"reference">),
                    label: this.string(),
                    dest: this.destination(),
                    title: this.optional(() => this.string())
                };
            case "topic":
                return { ...(base as Base<"topic">), name: this.string() };
            case "cite": {
                const citations = this.count();
                return {
                    ...(base as Base<"cite">),
                    citations: this.nodes(citations).take(citations) as Citation[]
                };
            }
            case "definitionList": {
                const definitions = this.count();
                return {
                    ...(base as Base<"definitionList">),
                    definitions: this.nodes(definitions).take(definitions) as Definition[]
                };
            }
            case "definition": {
                const term = this.count();
                const bodies = this.list(() => this.count());
                const compact = this.bool();
                const nodes = this.nodes(bodies.reduce((sum, count) => sum + count, term));
                return {
                    ...(base as Base<"definition">),
                    term: nodes.take(term),
                    content: bodies.map((count) => nodes.take(count)),
                    compact
                };
            }
            case "citation": {
                const written = this.referent();
                const prefix = this.count();
                const suffix = this.count();
                // An inline note's Footnote is the first node the record takes.
                const nodes = this.nodes((written === null ? 1 : 0) + prefix + suffix);
                const referent: CitationReferent = written ?? {
                    kind: "footnote",
                    target: { kind: "note", footnote: nodes.optional(1) as Footnote }
                };
                return {
                    ...(base as Base<"citation">),
                    referent,
                    prefix: nodes.take(prefix),
                    suffix: nodes.take(suffix)
                };
            }
            case "footnote": {
                const label = this.optional(() => this.string());
                const content = this.count();
                return { ...(base as Base<"footnote">), label, content: this.nodes(content).take(content) };
            }
            case "metadata": {
                const value = (): MetadataValue | null => this.optional(() => this.metadataValue());
                return {
                    ...(base as Base<"metadata">),
                    name: value(),
                    title: value(),
                    subtitle: value(),
                    time: value(),
                    date: value(),
                    authors: value(),
                    keywords: value(),
                    abstract: value(),
                    state: value(),
                    comment: value()
                };
            }
        }
    }

    // ---- Definition tables -------------------------------------------------

    /** A table's definitions in source order, by id. */
    private table(): Target[] {
        return this.list(() => this.definitions.get(this.id())!);
    }

    /** The reference label table: each label that resolves, in byte order,
     * with the Reference it resolves to. */
    private labels(): ReadonlyMap<string, Reference> {
        return new Map(this.list(() => [this.string(), this.definitions.get(this.id()) as Reference]));
    }

    /**
     * The document with its members: the unit, the tables and the label
     * lookups, built here, once, over data the document carries. They are not
     * enumerable, so the document's enumerable fields stay its contract fields.
     */
    private document(
        root: Omit<Document, DocumentMembers>,
        footnotes: Footnote[],
        references: Reference[],
        labels: ReadonlyMap<string, Reference>
    ): Document {
        const footnoteFor = firstByLabel(footnotes);
        const member = (value: unknown): PropertyDescriptor => ({ value, enumerable: false });
        return Object.defineProperties(root, {
            unit: member(this.unit),
            footnotes: member(footnotes),
            references: member(references),
            footnote: member((label: string): Footnote | null => footnoteFor.get(label) ?? null),
            reference: member((label: string): Reference | null => labels.get(label) ?? null),
            scope: member(function (this: Document, node: Markup, source: string) {
                return scopeOf(this, node, source);
            }),
            nodeAt: member(function (this: Document, position: Position, source: string) {
                return nodeAt(this, position, source);
            }),
            dump: member(function (this: Document, nodeOrSource: Markup | string, source?: string) {
                return typeof nodeOrSource === "string"
                    ? MarkupDumper.dump(this, nodeOrSource)
                    : MarkupDumper.dump(this, nodeOrSource, source as string);
            })
        }) as Document;
    }

    /** The `count` nodes on top of the stack, handed out in field order. */
    private nodes(count: number): Nodes {
        return new Nodes(this.stack.splice(this.stack.length - count, count));
    }

    // ---- Values ------------------------------------------------------------

    private attributes(): Attributes {
        const classes = this.list(() => this.string());
        const records = this.list((): AttributeRecord => ({ name: this.string(), value: this.string() }));
        if (classes.length === 0 && records.length === 0) return Attributes.empty;
        return { classes, records };
    }

    private destination(): Destination {
        switch (this.branch()) {
            case 0:
                return { kind: "url", value: this.string() };
            case 1:
                return { kind: "cross", path: this.string(), anchor: this.optional(() => this.string()) };
            default:
                return { kind: "reference", label: this.string() };
        }
    }

    /** The referent as written, or null for an inline note: its `Footnote`
     * is a node of the record, which the record takes off the stack. */
    private referent(): CitationReferent | null {
        switch (this.branch()) {
            case 0:
                return { kind: "bib", key: this.string(), mode: this.index(bibModes) };
            default:
                return this.branch() === 0
                    ? { kind: "footnote", target: { kind: "label", value: this.string() } }
                    : null;
        }
    }

    private column(): TableColumn {
        return { flow: this.index(flows) };
    }

    private dimensions(): Dimensions {
        return { width: this.int(), height: this.optional(() => this.int()) };
    }

    private metadataValue(): MetadataValue {
        if (this.branch() === 0) return { kind: "scalar", value: this.metadataScalar() };
        return { kind: "list", items: this.list(() => this.metadataListItem()) };
    }

    private metadataScalar(): MetadataScalar {
        switch (this.branch()) {
            case 0:
                return { kind: "null" };
            case 1:
                return { kind: "bool", value: this.bool() };
            case 2:
                return { kind: "number", value: this.string() };
            default:
                return { kind: "text", value: this.string() };
        }
    }

    private metadataListItem(): MetadataListItem {
        return this.branch() === 0 ? { kind: "number", value: this.string() } : { kind: "text", value: this.string() };
    }

    // ---- Primitives --------------------------------------------------------

    private optional<T>(read: () => T): T | null {
        return this.bool() ? read() : null;
    }

    /** The node count of a `K?` field. */
    private presence(): number {
        return this.bool() ? 1 : 0;
    }

    private list<T>(read: () => T): T[] {
        return Array.from({ length: this.count() }, read);
    }

    private count(): number {
        return this.u32();
    }

    private branch(): number {
        return this.u8();
    }

    private index<T>(values: readonly T[]): T {
        return values[this.u8()]!;
    }

    private bool(): boolean {
        return this.u8() === 1;
    }

    private string(): string {
        const length = this.u32();
        const start = this.take(length);
        return this.utf8.decode(this.bytes.subarray(start, start + length));
    }

    /** An i64 Int as a JavaScript number. */
    private int(): number {
        const start = this.take(8);
        return this.view.getInt32(start + 4, true) * 0x1_0000_0000 + this.view.getUint32(start, true);
    }

    /** A u64 node id as a JavaScript number. */
    private id(): number {
        const start = this.take(8);
        return this.view.getUint32(start + 4, true) * 0x1_0000_0000 + this.view.getUint32(start, true);
    }

    private u8(): number {
        return this.view.getUint8(this.take(1));
    }

    private u32(): number {
        return this.view.getUint32(this.take(4), true);
    }

    /** Advances past `length` bytes and returns where they start. */
    private take(length: number): number {
        const start = this.offset;
        this.offset = start + length;
        return start;
    }
}

/** One record's nodes, handed to its fields in order. */
class Nodes {
    private next = 0;

    constructor(private readonly nodes: readonly Markup[]) {}

    take(count: number): readonly Markup[] {
        this.next += count;
        return this.nodes.slice(this.next - count, this.next);
    }

    optional(count: number): Markup | null {
        return count === 0 ? null : this.nodes[this.next++]!;
    }
}

/** The first node of each label, in the table's source order. A null label
 * is an inline note's or an anonymous definition's and names nothing. */
function firstByLabel<Node extends Footnote>(nodes: readonly Node[]): ReadonlyMap<string, Node> {
    const map = new Map<string, Node>();
    for (const node of nodes) {
        if (node.label !== null && !map.has(node.label)) map.set(node.label, node);
    }
    return map;
}
