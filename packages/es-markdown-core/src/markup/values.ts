import type { Footnote } from "./footnote.js";

/** How a document counts columns: UTF-8 bytes or UTF-16 code units. Storage
 * stays UTF-8 either way; the unit only counts what a scope query takes and
 * returns. */
export type TextUnit = "utf8" | "utf16";

/** Editor coordinates: a line counted from 1, and a column counted from 1 in
 * the document's text unit. Not JavaScript string indices. */
export interface Position {
    readonly line: number;
    readonly column: number;
}

/**
 * Editor coordinates of a node's span, computed on request from it and the
 * source (`Document.scope`). `start` is the position of the span's
 * first byte, where a line terminator is the column after its line's last
 * character. `end` is the line holding the byte just past the run's last byte
 * and the column count from that line's start to it, so a span that ends right
 * after a line terminator ends at `L:0` of the next line, and a zero-byte
 * document is `1:1..1:0`. Not a substring or half-open range.
 */
export interface Scope {
    readonly start: Position;
    readonly end: Position;
}

/**
 * A node's range of the source, in bytes of the UTF-8 source from its start:
 * `start` is the node's first byte that is no prefix of a container around
 * it, `end` the byte after its last. Scopes are computed on request from it
 * and the source.
 */
export interface Bounds {
    readonly start: number;
    readonly end: number;
}

export type ListFlavor = "bullet" | "ordered";
/** The status a list item's task check gives it: `[ ]`, `[x]` or `[X]`, `[?]` and `[-]`. */
export type TaskStatus = "open" | "done" | "question" | "cancelled";
/** The punctuation after an ordered-list number: `1.` or `1)`. */
export type OrderedListDelimiter = "period" | "parenthesis";
/**
 * The target of a `Link`, `Embed` or `Reference`: a tagged value, not a
 * node, so it has no id, no span and no children, and a branch's fields
 * exist only in that branch. A direct link or image and every `Reference` own
 * the `url` branch, the complete semantic destination the inherited grammar
 * produced -- decoded, not percent-encoded, normalized, or resolved, and
 * possibly empty. A reference link or image owns the `reference` branch, the
 * normalized label it names: the first `Reference` in document source order
 * whose label is equal (`Document.reference`). The `cross`
 * branch is the workspace address a cross link produces.
 */
export type Destination =
    | { readonly kind: "url"; readonly value: string }
    | { readonly kind: "cross"; readonly path: string; readonly anchor: string | null }
    | { readonly kind: "reference"; readonly label: string };
export type Placement = "embedded" | "standalone";
/**
 * How a bibliographic citation is rendered: `[@key]` is `normal`, `@key` in
 * running text names the author in text, and `-@key` suppresses the author.
 */
export type BibMode = "normal" | "authorInText" | "suppressAuthor";
/**
 * What a `Citation` names: a tagged value, not a node, so it has no id or
 * span, and a branch's fields exist only in that branch. The `bib` branch is
 * produced by bibliography citations; every referenced or inline footnote call
 * produces the `footnote` branch.
 */
export type CitationReferent =
    | { readonly kind: "bib"; readonly key: string; readonly mode: BibMode }
    | { readonly kind: "footnote"; readonly target: FootnoteTarget };

/**
 * The footnote a footnote referent names: a label, which names the first
 * `Footnote` in document source order whose label is equal
 * (`Document.footnote`), or an inline note's `Footnote`, which the referent
 * owns.
 */
export type FootnoteTarget =
    { readonly kind: "label"; readonly value: string } | { readonly kind: "note"; readonly footnote: Footnote };
