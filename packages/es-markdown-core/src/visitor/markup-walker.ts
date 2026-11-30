import type { Markup } from "../markup/markup.js";
import type { MarkupVisitPhase, MarkupVisitor } from "./markup-visitor.js";

/** Walks markup depth first with an explicit stack, reporting both phases to the visitor. */
export function walk(root: Markup, visitor: MarkupVisitor): void {
    traverse(root, (node, phase) => dispatch(visitor, node, phase));
}

/** The walk the dumper drives: the document's walk with only `target`'s
 * tree reported to `visitor`. */
export function walkTree(document: Markup, target: Markup, visitor: MarkupVisitor): void {
    let inside = false;
    traverse(document, (node, phase) => {
        if (!inside && node !== target) return;
        inside = !(node === target && phase === "exit");
        dispatch(visitor, node, phase);
    });
}

/** One visit of the canonical walk: the node and its phase. */
export type Visit = (node: Markup, phase: MarkupVisitPhase) => void;

interface Frame {
    readonly node: Markup;
    readonly relations: readonly (readonly Markup[])[];
    relation: number;
    index: number;
}

/**
 * The canonical walk: every node enters, its relations follow in canonical
 * order with each relation in stored order, then it exits. The work stack
 * holds one frame per level, so depth is data, not call stack.
 */
export function traverse(root: Markup, each: Visit): void {
    const frames: Frame[] = [];
    const enter = (node: Markup): void => {
        each(node, "enter");
        frames.push({ node, relations: relations[node.kind](node as never), relation: 0, index: 0 });
    };
    enter(root);
    while (frames.length > 0) {
        const frame = frames[frames.length - 1]!;
        const nodes = frame.relations[frame.relation];
        if (nodes === undefined) {
            frames.pop();
            each(frame.node, "exit");
        } else if (frame.index < nodes.length) {
            const node = nodes[frame.index]!;
            frame.index += 1;
            enter(node);
        } else {
            frame.relation += 1;
            frame.index = 0;
        }
    }
}

/** Calls the visitor's method for the node's kind. The mapped union keeps
 * the kind and its node correlated during indexed dispatch. */
function dispatch<Kind extends Markup["kind"]>(
    visitor: MarkupVisitor,
    node: { [Key in Kind]: Extract<Markup, { kind: Key }> }[Kind],
    phase: MarkupVisitPhase
): void {
    visitor[node.kind](node, phase);
}

const none: readonly (readonly Markup[])[] = [];

/**
 * Every kind's owned Markup relations in canonical order. An absent optional
 * field is no relation. Every kind must specify its relations.
 */
const relations: {
    [Kind in Markup["kind"]]: (node: Extract<Markup, { kind: Kind }>) => readonly (readonly Markup[])[];
} = {
    document: (node) => (node.metadata === null ? [node.content] : [[node.metadata], node.content]),
    callout: (node) => (node.title === null ? [node.content] : [node.title, node.content]),
    paragraph: (node) => [node.content],
    heading: (node) => [node.content],
    list: (node) => [node.items],
    listItem: (node) => [node.content],
    table: (node) => [node.head, node.content],
    tableRow: (node) => [node.cells],
    tableCell: (node) => [node.content],
    directiveBlock: (node) => (node.label === null ? [node.content] : [[node.label], node.content]),
    directiveLabel: (node) => [node.content],
    emphasis: (node) => [node.content],
    strong: (node) => [node.content],
    strikethrough: (node) => [node.content],
    mark: (node) => [node.content],
    insertion: (node) => [node.content],
    span: (node) => [node.content],
    superscript: (node) => [node.content],
    subscript: (node) => [node.content],
    link: (node) => [node.content],
    embed: (node) => [node.content],
    directive: (node) => (node.label === null ? none : [[node.label]]),
    cite: (node) => [node.citations],
    definitionList: (node) => [node.definitions],
    definition: (node) => [node.term, ...node.content],
    citation: (node) =>
        node.referent.kind === "footnote" && node.referent.target.kind === "note"
            ? [[node.referent.target.footnote], node.prefix, node.suffix]
            : [node.prefix, node.suffix],
    footnote: (node) => [node.content],
    thematicBreak: () => none,
    codeBlock: () => none,
    htmlBlock: () => none,
    formulaBlock: () => none,
    text: () => none,
    softBreak: () => none,
    lineBreak: () => none,
    code: () => none,
    html: () => none,
    crossLink: () => none,
    crossEmbed: () => none,
    comment: () => none,
    topic: () => none,
    formula: () => none,
    metadata: () => none,
    reference: () => none
};
