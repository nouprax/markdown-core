import type { Markup } from "../markup/markup.js";

/** Whether `node`'s source holds the byte at `offset`. */
export function holds(node: Markup, offset: number): boolean {
    return node.span.start <= offset && offset < node.span.end;
}
