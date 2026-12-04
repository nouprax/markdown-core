import type { Flow } from "./common/constraints.js";
import type { Attributes } from "./markup/attributes.js";
import type { Markup } from "./markup/markup.js";
import type { Bounds, ListFlavor, OrderedListDelimiter, TaskStatus } from "./markup/values.js";

/**
 * What the bytes of a `Token` are:
 * - `content`: text the node presents;
 * - `delimiter`: syntax the node hides or styles;
 * - `prefix`: what continues a container on a line (`>`, a list marker,
 *   container indentation);
 * - `space`: whitespace that means nothing, line endings, blank lines;
 * - `literal`: marker bytes that were refused.
 */
export type TokenClass = "content" | "delimiter" | "prefix" | "space" | "literal";

/** The side of a delimiter in its construct; `inner` is between the two, as
 * `](` of a link. */
export type MarkRole = "open" | "close" | "inner";

/**
 * Whether a delimiter formed its construct:
 * - `paired`: it did;
 * - `unclosed`: it could open, and its host (for a block: the document) ended
 *   before a byte refused it;
 * - `unmatched`: it could close or open, and nothing was left to pair with;
 * - `unresolved`: its brackets are balanced, and no resource or definition is
 *   there.
 */
export type MarkState = "paired" | "unclosed" | "unmatched" | "unresolved";

/** The delimiter on the other side of a construct: the token at `token` of
 * this tile, or the other fence of the container at `depth` of the tile's
 * path, which is in another tile (`Snapshot.partnerOf` finds it). */
export type Partner =
    { readonly kind: "local"; readonly token: number } | { readonly kind: "container"; readonly depth: number };

/** A delimiter: its side, whether it formed its construct, and its partner. */
export interface DelimiterMark {
    readonly role: MarkRole;
    readonly state: MarkState;
    readonly partner: Partner | null;
}

/** What a `Token` is part of: the node at pre-order `ordinal` of the tile's
 * nodes, the container at `depth` of the tile's path, or the tile itself
 * (blank lines between blocks). */
export type TokenOwner =
    | { readonly kind: "node"; readonly ordinal: number }
    | { readonly kind: "container"; readonly depth: number }
    | { readonly kind: "tile" };

/** One run of source of a tile and what it is to its node. The tokens of a
 * tile are in source order and partition it. `bounds` is in the session's
 * `TextUnit`. `mark` is present for a `delimiter` alone. */
export interface Token {
    readonly bounds: Bounds;
    readonly class: TokenClass;
    readonly mark: DelimiterMark | null;
    readonly owner: TokenOwner;
}

/** The fields of a container's node that are not nodes. */
export type ContainerProps =
    | { readonly kind: "callout"; readonly variant: string | null; readonly collapsed: boolean | null }
    | {
          readonly kind: "list";
          readonly flavor: ListFlavor;
          readonly start: number | null;
          readonly delimiter: OrderedListDelimiter | null;
          readonly tight: boolean;
      }
    | { readonly kind: "listItem"; readonly status: TaskStatus | null }
    /** `columns` are the alignments of the columns that the tile has cells
     * in: each column of the table, but in a tile that holds no whole row of
     * it. A part of one row is in the columns from `tableRow.column` on. */
    | { readonly kind: "table"; readonly columns: readonly Flow[] }
    /** A row of a table that is in more than one tile: `head` tells the head
     * row, and `column` the column of its first cell in the tile. */
    | { readonly kind: "tableRow"; readonly head: boolean; readonly column: number }
    | {
          readonly kind: "codeBlock";
          readonly info: string | null;
          readonly language: string | null;
          readonly fenced: boolean;
          readonly closed: boolean;
      }
    | { readonly kind: "formulaBlock" }
    | { readonly kind: "footnote"; readonly label: string | null }
    | { readonly kind: "directiveBlock"; readonly name: string }
    | { readonly kind: "definitionList" }
    | { readonly kind: "definition"; readonly compact: boolean; readonly bodyIndex: number }
    | { readonly kind: "paragraph" }
    | { readonly kind: "heading"; readonly level: number };

/** The start of a container, in the tile that holds it: from the start of the
 * container to its first content in the tile, and how many of its first nodes
 * in the tile are its title, label, term or head, not its content. */
export interface ContainerOpener {
    readonly bounds: Bounds;
    readonly headNodes: number;
}

/** A container that reaches past one tile, as that tile sees it. `opener` is
 * present in the tile the container starts in. */
export interface ContainerHead {
    readonly props: ContainerProps;
    readonly anchor: string | null;
    readonly attributes: Attributes;
    readonly opener: ContainerOpener | null;
}

/** The lines one tile holds of a fenced code or formula block, without
 * container prefixes and fence indentation. */
export interface LeafPiece {
    readonly bounds: Bounds;
    readonly literal: string;
}

/**
 * What one tile adds to the document: the containers that reach past the
 * tile (`path`, outermost first, each one in the one before it), its complete
 * nodes in source order, and the share the tile holds of a fenced block. The
 * nodes are, for each container of the path that starts here, the nodes of
 * its head (`ContainerOpener.headNodes`), and then the nodes in the last
 * container of the path, or in the document when the path is empty. Every
 * offset, each node's `span` included, is in the session's `TextUnit`.
 */
export interface TileNodes {
    readonly bounds: Bounds;
    readonly path: readonly ContainerHead[];
    readonly nodes: readonly Markup[];
    readonly piece: LeafPiece | null;
}
