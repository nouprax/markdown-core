import {
    Document,
    Session,
    type ApplyEditsOptions,
    type CommittedEdit,
    type ContainerDelta,
    type Edit,
    type EditDiff,
    type ShellField,
    type TileDelta,
    type Cause,
    type SessionOptions,
    Profile,
    Snapshot,
    type Feature,
    type ProfileBase,
    type ProfileRefusal,
    type Token,
    type TokenOwner,
    type TileNodes,
    type NodeHead,
    type PartTableColumns,
    Attributes,
    type Record,
    type MetadataValue,
    type MetadataScalar,
    type MetadataListItem,
    type Embed,
    type CrossLink,
    type CrossEmbed,
    type Destination,
    type Dimensions,
    type Bounds,
    type FootnoteTarget,
    type Position,
    type Scope,
    type TextUnit,
    type ErrorCode,
    MarkdownCoreError,
    MarkupDumper,
    markupEquals,
    walk,
    type Citation,
    type CitationReferent,
    type Footnote,
    type Reference,
    type Heading,
    type Markup,
    type Table,
    type TableCell,
    type TableColumn,
    type TableRow,
    type MarkupVisitor,
    type MarkupVisitPhase,
    type Metadata
} from "@nouprax/es-markdown-core";

const document: Document = Document.parse("# typed");
// @ts-expect-error the dialect has no switches: parse takes the source and a unit, nothing else
Document.parse("# typed", { tables: true });
const unit: TextUnit = Document.parse("# typed", { unit: "utf8" }).unit;
// @ts-expect-error a unit is UTF-8 or UTF-16
Document.parse("# typed", { unit: "utf32" });
const sessionOptions: SessionOptions = { unit: "utf16" };
const session: Session = Session.open("# typed", sessionOptions);
const sessionRev: number = session.revision;
const editItem: Edit = { start: 0, end: 1, text: "##" };
const applyOptions: ApplyEditsOptions = { baseRevision: sessionRev };
const editDiff: EditDiff = session.applyEdits([editItem], applyOptions);
const committedEdit: CommittedEdit | undefined = editDiff.textEdits[0];
const tileDelta: TileDelta | undefined = editDiff.tiles[0];
const touchedParts: readonly Bounds[] | undefined = tileDelta?.touchedParts;
const tileCause: Cause | undefined = tileDelta?.causes[0];
const containerDelta: ContainerDelta | undefined = editDiff.containers[0];
const alteredField: ShellField | undefined = containerDelta?.alteredFields[0];
const sessionDoc: Document = session.document();
const sessionText: string = session.text();
session.close();
void [committedEdit, tileDelta, touchedParts, tileCause, containerDelta, alteredField, sessionDoc, sessionText];
const profile: Profile = Profile.commonMark.enabling("tables").disabling("citations");
const base: ProfileBase = profile.base;
const enabled: readonly Feature[] = profile.enable;
// @ts-expect-error a feature is one of the dialect's
Profile.core.enabling("smartPunctuation");
// @ts-expect-error a profile is made from a base
new Profile("core", [], []);
const chosen: Session = new Session("# typed", { profile });
const snapshot: Snapshot = chosen.snapshot();
const tileTokens: readonly Token[] = snapshot.tileTokens(0);
const tokenOwner: TokenOwner | undefined = tileTokens[0]?.owner;
const tileNodes: TileNodes = snapshot.tileNodes(0);
const tileHead: NodeHead | undefined = tileNodes.path[0];
const tileShell: Markup | undefined = tileHead?.shell;
const tileMarkup: readonly Markup[] = tileNodes.nodes;
const tileIndex: number | null = snapshot.tileAt(0);
const unitOffset: number | null = snapshot.unitAt(0);
const cellCol: number | null = snapshot.cellColumnAt(0, 0);
const tableCols: readonly TableColumn[] | null = snapshot.tableColumns(0);
const partTableCols: PartTableColumns | null = snapshot.partTableColumns(0, { start: 0, end: 1 });
const switched: EditDiff = chosen.setProfile(Profile.core);
const refusal: ProfileRefusal | null = new MarkdownCoreError("invalidProfile").refusal;
void [
    base,
    enabled,
    tokenOwner,
    tileShell,
    tileMarkup,
    tileIndex,
    unitOffset,
    cellCol,
    tableCols,
    partTableCols,
    switched,
    refusal
];
snapshot.close();
chosen.close();
const dump: string = document.dump("# typed");
const explicitDump: string = MarkupDumper.dump(document, "# typed");
const nodeDump: string = document.dump(document.content[0]!, "# typed");
const explicitNodeDump: string = MarkupDumper.dump(document, document.content[0]!, "# typed");
// @ts-expect-error a dump is computed from the source
document.dump();
void [unit, dump, explicitDump, nodeDump, explicitNodeDump];
const id: number = document.id;
const span: Bounds = document.content[0]!.span;
const scope: Scope = document.scope(document.content[0]!, "# typed");
const position: Position = { line: 1, column: 3 };
const hit: Markup | null = document.nodeAt(position, "# typed");
try {
    document.scope(document.content[0]!, "");
} catch (error) {
    if (error instanceof MarkdownCoreError) {
        const code: ErrorCode = error.code;
        const message: string = error.message;
        void [code, message];
    }
}
const codes: readonly ErrorCode[] = [
    "allocationFailed",
    "outOfBounds",
    "kindMismatch",
    "staleRevision",
    "invalidEdit",
    "sessionClosed",
    "invalidProfile"
];
// @ts-expect-error the codes are closed
const unknownCode: ErrorCode = "invalidArgument";
// @ts-expect-error an error's code is readonly
new MarkdownCoreError("outOfBounds").code = "kindMismatch";
void [codes, unknownCode];
const equal: boolean = markupEquals(document, Document.parse("# typed"));
const footnotes: readonly Footnote[] = document.footnotes;
const footnote: Footnote | null = document.footnote("label");
const references: readonly Reference[] = document.references;
const target: Reference | null = document.reference("label");
// @ts-expect-error a label names a Reference, nothing else
const footnoteTarget: Footnote | null = document.reference("label");
void [id, span, scope, hit, equal, footnotes, footnote, references, target, footnoteTarget];
const visitor: MarkupVisitor = {
    citation: (node) => {
        void node.kind;
    },
    footnote: (node) => {
        void node.kind;
    },
    metadata: (node) => {
        void node.kind;
    },
    reference: (node) => {
        void node.kind;
    },

    document: (node) => {
        void node.kind;
    },
    callout: (node) => {
        void node.kind;
    },
    paragraph: (node) => {
        void node.kind;
    },
    heading(heading) {
        const inferred: Heading = heading;
        void inferred.level;
    },
    thematicBreak: (node) => {
        void node.kind;
    },
    list: (node) => {
        void node.kind;
    },
    listItem: (node) => {
        void node.kind;
    },
    codeBlock: (node) => {
        void node.kind;
    },
    htmlBlock: (node) => {
        void node.kind;
    },
    formulaBlock: (node) => {
        void node.kind;
    },
    table: (node) => {
        void node.kind;
    },
    tableRow: () => undefined,
    tableCell: (node) => {
        void node.kind;
    },
    directiveBlock: (node) => {
        void node.kind;
    },
    directiveLabel: (node) => {
        void node.kind;
    },
    text: (node) => {
        void node.kind;
    },
    softBreak: (node) => {
        void node.kind;
    },
    lineBreak: (node) => {
        void node.kind;
    },
    code: (node) => {
        void node.kind;
    },
    html: (node) => {
        void node.kind;
    },
    comment: (node) => {
        void node.kind;
    },
    crossLink: (node) => {
        void node.kind;
    },
    crossEmbed: (node) => {
        void node.kind;
    },
    formula: (node) => {
        void node.kind;
    },
    emphasis: (node) => {
        void node.kind;
    },
    strong: (node) => {
        void node.kind;
    },
    strikethrough: (node) => {
        void node.kind;
    },
    mark: (node) => {
        void node.kind;
    },
    insertion: (node) => {
        void node.kind;
    },
    span: (node) => {
        void node.kind;
    },
    superscript: (node) => {
        void node.kind;
    },
    subscript: (node) => {
        void node.kind;
    },
    definitionList: (node) => {
        void node.kind;
    },
    definition: (node) => {
        void node.kind;
    },
    link(link) {
        // @ts-expect-error the inferred Link parameter has no dimensions
        void link.dimensions;
        const dest: Destination = link.dest;
        if (dest.kind === "reference") {
            const label: string = dest.label;
            // @ts-expect-error the reference branch has no url value
            void dest.value;
            void label;
        }
        void link.kind;
    },
    embed(embed) {
        const inferred: Embed = embed;
        const dimensions: Dimensions | null = inferred.dimensions;
        // @ts-expect-error Embed is not a Heading
        void embed.level;
        void dimensions;
        void embed.kind;
    },
    directive: (node) => {
        void node.kind;
    },
    topic: (node) => {
        void node.name;
    },
    cite: (node) => {
        void node.kind;
    }
};
walk(document, visitor);
// @ts-expect-error node-level dispatch is not public
document.accept(visitor);
// @ts-expect-error a document cannot be passed to the Embed callback
visitor.embed(document, "enter");
const mismatchedVisitor: MarkupVisitor = {
    ...visitor,
    // @ts-expect-error the Embed handler cannot accept only Headings
    embed: (heading: Heading) => {
        void heading.level;
    }
};
void mismatchedVisitor;
const { embed: omitted, ...remaining } = visitor;
// @ts-expect-error even one missing kind makes a visitor incomplete
const missingEmbed: MarkupVisitor = remaining;
void [omitted, missingEmbed];
const walkingVisitor: MarkupVisitor = {
    document: () => undefined,
    callout: () => undefined,
    paragraph: () => undefined,
    thematicBreak: () => undefined,
    list: () => undefined,
    listItem: () => undefined,
    codeBlock: () => undefined,
    htmlBlock: () => undefined,
    formulaBlock: () => undefined,
    table: () => undefined,
    tableRow: () => undefined,
    tableCell: () => undefined,
    directiveBlock: () => undefined,
    directiveLabel: () => undefined,
    text: () => undefined,
    softBreak: () => undefined,
    lineBreak: () => undefined,
    code: () => undefined,
    html: () => undefined,
    crossLink: () => undefined,
    crossEmbed: () => undefined,
    comment: () => undefined,
    formula: () => undefined,
    emphasis: () => undefined,
    strong: () => undefined,
    strikethrough: () => undefined,
    mark: () => undefined,
    insertion: () => undefined,
    span: () => undefined,
    superscript: () => undefined,
    subscript: () => undefined,
    link: () => undefined,
    embed: () => undefined,
    directive: () => undefined,
    topic: () => undefined,
    cite: () => undefined,
    definitionList: () => undefined,
    definition: () => undefined,
    metadata: () => undefined,
    heading(heading, phase) {
        const inferred: Heading = heading;
        const inferredPhase: MarkupVisitPhase = phase;
        void [inferred.level, inferredPhase];
    },
    // Owned elements use the same discriminated Markup union.
    citation(citation, phase) {
        const inferred: Citation = citation;
        const referent: CitationReferent = inferred.referent;
        if (referent.kind === "footnote") {
            const target: FootnoteTarget = referent.target;
            const note: Footnote | null = target.kind === "note" ? target.footnote : null;
            // @ts-expect-error a label target owns no footnote
            if (target.kind === "label") void target.footnote;
            void note;
        }
        // @ts-expect-error a referent names its footnote through its target
        if (referent.kind === "footnote") void referent.id;
        const inferredPhase: MarkupVisitPhase = phase;
        const node: Markup = citation;
        const kind: "citation" = node.kind;
        void kind;
        void [referent, inferredPhase];
    },
    reference(reference, phase) {
        const inferred: Reference = reference;
        const label: string = inferred.label;
        const dest: Destination = inferred.dest;
        const title: string | null = inferred.title;
        // @ts-expect-error a Reference is a leaf and owns no content
        void inferred.content;
        const inferredPhase: MarkupVisitPhase = phase;
        void [label, dest, title, inferredPhase];
    },
    footnote(footnote, phase) {
        const inferred: Footnote = footnote;
        const inferredPhase: MarkupVisitPhase = phase;
        const label: string | null = inferred.label;
        const nodeId: number = inferred.id;
        void [label, nodeId, inferredPhase];
    }
};
walk(document, walkingVisitor);
// @ts-expect-error every callback is a no-result callback, even in a mixed object
walk(document, { ...walkingVisitor, text: () => 1 });
// @ts-expect-error the phase domain is closed
visitor.document(document, "unknown");
const { citation: omittedCitation, ...remainingWalking } = walkingVisitor;
// @ts-expect-error every Markup callback is required
const missingCitation: MarkupVisitor = remainingWalking;
void [omittedCitation, missingCitation];
// @ts-expect-error recursively readonly content cannot be replaced
document.content[0] = document;
// @ts-expect-error a span is readonly
document.span = { start: 0, end: 1 };
// @ts-expect-error span values cannot be mutated
document.span.start = 2;
const bounds: Bounds = { start: 2, end: 3 };
// @ts-expect-error a span is its start and end alone
const extraBounds: Bounds = { start: 2, end: 3, length: 1 };
void [bounds, extraBounds];
// @ts-expect-error ids are readonly
document.id = 2;
// @ts-expect-error dump methods cannot be replaced
document.dump = () => "replacement";

declare const table: Table;
const rowMarkup: Markup = table.head[0]!;
const row: TableRow = table.head[0]!;
const cellMarkup: Markup = row.cells[0]!;
const cell: TableCell = row.cells[0]!;
void rowMarkup;
void cellMarkup;
void cell;

// @ts-expect-error MarkupVisitor is exhaustive and requires one method per Markup kind
const incompleteVisitor: MarkupVisitor = {
    document: (node) => {
        void node.kind;
    }
};
void incompleteVisitor;

// @ts-expect-error MarkupVisitor is exhaustive and requires one method per Markup kind
const incompleteWalkingVisitor: MarkupVisitor = {
    document: (node, phase) => {
        void node;
        void phase;
    }
};
void incompleteWalkingVisitor;

const anchor: string | null = document.anchor;
const attributes: Attributes = document.attributes;
const empty: Attributes = Attributes.empty;
const record: Record = { name: "k", value: "1" };
const scalar: MetadataScalar = { kind: "number", value: "9007199254740993" };
const listItem: MetadataListItem = { kind: "text", value: "" };
const metadataValue: MetadataValue = { kind: "scalar", value: scalar };
const metadata: Metadata = {
    kind: "metadata",
    id: 2,
    span: { start: 0, end: 0 },
    anchor: null,
    attributes: empty,
    name: metadataValue,
    title: null,
    subtitle: null,
    time: null,
    date: null,
    authors: null,
    keywords: null,
    abstract: null,
    state: null,
    comment: null
};
const parsedMetadata: Metadata | null = document.metadata;
void [anchor, attributes, empty, record, listItem, metadata, parsedMetadata];
declare const image: Embed;
const dimensions: Dimensions | null = image.dimensions;
const standaloneSize: Dimensions = { width: 640, height: null };
void [dimensions, standaloneSize];
// @ts-expect-error dimensions require width
const heightOnly: Dimensions = { height: 480 };
// @ts-expect-error dimensions are values, not Markup
const sizeNode: Markup = standaloneSize;
void [heightOnly, sizeNode];
// @ts-expect-error dimensions are immutable
standaloneSize.width = 800;
// @ts-expect-error attributes are recursively readonly
attributes.classes[0] = "replacement";
// @ts-expect-error metadata fields are readonly
metadata.name = metadataValue;
// @ts-expect-error an attribute record is a value, not Markup
const recordMarkup: Markup = record;
void recordMarkup;

declare const crossLink: CrossLink;
declare const crossEmbed: CrossEmbed;
const embedSize: Dimensions | null = crossEmbed.dimensions;
void embedSize;
// @ts-expect-error ordinary cross links have no dimensions
void crossLink.dimensions;
// @ts-expect-error the node kind replaces the old embedded flag
void crossLink.embedded;
// @ts-expect-error CrossEmbed also has no redundant embedded flag
void crossEmbed.embedded;

// @ts-expect-error dispatch is internal; walk is the only visitor execution API
import { visit } from "@nouprax/es-markdown-core";
void visit;
