import { MarkdownCoreError } from "./common/markdown-core-error.js";
import type { Document } from "./markup/document.js";
import type { Bounds, TextUnit } from "./markup/values.js";
import {
    applySessionEdits,
    closeSession,
    openSession,
    sessionDocument,
    sessionRevision,
    sessionText
} from "./runtime/parser.js";

/** One text replacement over `[start, end)` in the session's `TextUnit`. */
export interface Edit {
    readonly start: number;
    readonly end: number;
    readonly text: string;
}

/** A committed edit: the range it replaced in the text before the batch and
 * the range it gave in the text after it, both in the session's `TextUnit`. */
export interface CommittedEdit {
    readonly oldRange: Bounds;
    readonly newRange: Bounds;
}

/**
 * Why a tile is listed in an `EditDiff`.
 *
 * - `text`: source inside the tile changed.
 * - `structure`: what the tile contributes (its nodes, its share of a split
 *   leaf, its container openers or its tokens) changed.
 * - `reference`: a definition one of its hosts looks up appeared, went or
 *   resolves to another target.
 * - `container`: a field of a container around the tile changed (a list's
 *   `tight`, a table's columns, a fence's `closed`, opener attributes or a
 *   block identifier), with the tile's own source unchanged.
 */
export type Cause = "text" | "structure" | "reference" | "container";

/** One changed tile. `old` is `null` for an inserted tile and `new` is `null`
 * for a removed one; both are in the session's `TextUnit`. */
export interface TileDelta {
    readonly owner: number;
    readonly old: Bounds | null;
    readonly new: Bounds | null;
    readonly causes: readonly Cause[];
}

/**
 * What `Session.applyEdits` committed: the text edits and every tile that is
 * not what it was, ordered by new position, then old. A tile that is not
 * listed is unchanged except for the shift `textEdits` gives.
 */
export interface EditDiff {
    readonly baseRevision: number;
    readonly newRevision: number;
    readonly textEdits: readonly CommittedEdit[];
    readonly tiles: readonly TileDelta[];
}

/** Options when opening an incremental `Session`. */
export interface SessionOptions {
    readonly unit?: TextUnit;
}

/** Options when applying a batch of edits to a `Session`. */
export interface ApplyEditsOptions {
    readonly baseRevision?: number;
}

const sessionRegistry = new FinalizationRegistry<number>((handle) => {
    closeSession(handle);
});

/**
 * Versioned incremental Markdown editing session.
 *
 * `applyEdits` updates only affected syntax regions without materializing a
 * full JS `Document` value tree on every keystroke; `document()` materializes
 * an immutable `Document` on demand, and `text()` exports the current UTF-8
 * string on demand.
 */
export class Session {
    readonly unit: TextUnit;
    private handle: number;

    constructor(source: string = "", options?: SessionOptions) {
        const unit: TextUnit = options?.unit ?? "utf16";
        this.unit = unit;
        this.handle = openSession(source, unit);
        sessionRegistry.register(this, this.handle, this);
    }

    /** Opens a new incremental editing session over `source`. */
    static open(source: string = "", options?: SessionOptions): Session {
        return new Session(source, options);
    }

    /** Current committed revision number, starting at `1`. */
    get revision(): number {
        return sessionRevision(this.requireOpen());
    }

    /**
     * Atomically validates and commits `edits` (counted in `this.unit`),
     * advancing the session when effective edits are present and returning
     * the committed `EditDiff`.
     */
    applyEdits(edits: readonly Edit[], options?: ApplyEditsOptions): EditDiff {
        const handle = this.requireOpen();
        const baseRevision = options?.baseRevision ?? sessionRevision(handle);
        return applySessionEdits(handle, baseRevision, edits);
    }

    /** Materializes the current revision's canonical `Document` on demand. */
    document(): Document {
        return sessionDocument(this.requireOpen(), this.unit);
    }

    /** Exports the current revision's full source string on demand. */
    text(): string {
        return sessionText(this.requireOpen());
    }

    /** Releases the underlying native session handle. Idempotent. */
    close(): void {
        if (this.handle !== 0) {
            sessionRegistry.unregister(this);
            closeSession(this.handle);
            this.handle = 0;
        }
    }

    private requireOpen(): number {
        if (this.handle === 0) throw new MarkdownCoreError("sessionClosed");
        return this.handle;
    }
}
