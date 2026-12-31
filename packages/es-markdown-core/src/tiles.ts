import type { Markup } from "./markup/markup.js";
import type { TableColumn } from "./markup/table.js";
import type { Bounds } from "./markup/values.js";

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
 * those that were read, a delimiter of this tile outside the part of it that
 * was read, or the other fence of the container at `depth` of the tile's
 * path, which is in another tile (`Snapshot.partnerOf` finds the last two). */
export type Partner =
    | { readonly kind: "local"; readonly token: number }
    | { readonly kind: "apart" }
    | { readonly kind: "container"; readonly depth: number };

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

/** The start of a container, in the tile that holds it: from the start of the
 * container to its first content in the tile, and how many of its first nodes
 * in the tile are its title, label, term or head, not its content. */
export interface ContainerOpener {
    readonly bounds: Bounds;
    readonly headNodes: number;
}

/**
 * A node that reaches past what was read of a tile, as that read sees it: a
 * container that holds nodes of the read, or a node of the tile that the read
 * is a part of.
 *
 * `shell` is the node, with its fields and none of the nodes it holds (a
 * `table` shell also leaves `columns` empty, queried on demand via
 * `Snapshot.tableColumns` and `Snapshot.partTableColumns`); its `span` is
 * empty, at zero, so no head changes when its node moves or is
 * more, and the whole of it is asked for (`Snapshot.containerBounds`). `slot` tells which of the lists of nodes that
 * `shell` holds takes what the read has of it after the nodes of its head
 * (`ContainerOpener.headNodes`): the title of a callout, the head of a table,
 * the label of a directive and the term of a definition are `0` and the
 * content after them `1`, each `: ` of a definition is one more, and a node
 * that holds one list has `0`. `closed` tells whether the fence that closes
 * the node is there, where a fence does: a fenced code block, a formula block,
 * a directive; a node that no fence closes is closed. `opener` is present in
 * the read that the node starts in.
 */
export interface NodeHead {
    readonly shell: Markup;
    readonly slot: number;
    readonly closed: boolean;
    readonly opener: ContainerOpener | null;
}

/** The lines one tile holds of a fenced code or formula block, without
 * container prefixes and fence indentation. */
export interface LeafPiece {
    readonly bounds: Bounds;
    readonly literal: string;
}

/**
 * What one tile, or a part of one, adds to the document: the nodes that reach
 * past what was read (`path`, outermost first, each one in the one before
 * it: the containers of the tile, and after them each node of the tile that a
 * part of it is inside), its complete
 * nodes in source order, and the share the tile holds of a fenced block. The
 * nodes are, for each container of the path that starts here, the nodes of
 * its head (`ContainerOpener.headNodes`), and then the nodes in the last
 * container of the path, or in the document when the path is empty. Each
 * `bounds` is in the session's `TextUnit`. The `span` of a node is a range of
 * the UTF-8 source, as it is in a `Document`, so a node of a tile is the node
 * that the document has there, and `Document.scope` and `Document.dump` take
 * it (`Snapshot.unitAt` gives a span in the unit).
 */
export interface TileNodes {
    readonly bounds: Bounds;
    readonly path: readonly NodeHead[];
    readonly nodes: readonly Markup[];
    readonly piece: LeafPiece | null;
}

/** Zero-based starting column index and column slice for a part of a table row
 * read via `Snapshot.partTableColumns`. */
export interface PartTableColumns {
    readonly startColumn: number;
    readonly columns: readonly TableColumn[];
}
