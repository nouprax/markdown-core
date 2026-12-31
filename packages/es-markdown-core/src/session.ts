import { MarkdownCoreError } from "./common/markdown-core-error.js";
import type { Document } from "./markup/document.js";
import type { TableColumn } from "./markup/table.js";
import type { Bounds, TextUnit } from "./markup/values.js";
import type { Feature } from "./feature.js";
import {
    applySessionEdits,
    closeSession,
    heldCellColumnAt,
    heldContainerBounds,
    heldDocument,
    heldPartnerOf,
    heldRevision,
    heldTableColumns,
    heldText,
    heldTileAt,
    heldTileCount,
    heldTileNodes,
    heldUnitAt,
    heldTileOf,
    heldTileTokens,
    holdSession,
    openSession,
    openSessionWithProfile,
    releaseHeld,
    sessionDocument,
    sessionRevision,
    sessionText,
    switchSessionProfile
} from "./runtime/parser.js";
import type { PartTableColumns, TileNodes, Token } from "./tiles.js";

/** A predefined profile: `core` is the Markdown Core dialect, every feature
 * on; `commonMark` is strict CommonMark 0.31.2, every feature off. */
export type ProfileBase = "core" | "commonMark";

/**
 * The dialect a `Session` reads: a base, plus the features in `enable`, minus
 * those in `disable`.
 *
 * ```ts
 * Profile.commonMark.enabling("tables", "strikethrough");
 * Profile.core.disabling("citations");
 * ```
 *
 * A profile is a value: `enabling` and `disabling` return another. One that
 * names a feature on both lists, or leaves a feature on without one it
 * requires (`spans` requires `attributes`), is refused when a session takes
 * it, with a `MarkdownCoreError` whose code is `"invalidProfile"`.
 */
export class Profile {
    /** The Markdown Core dialect. */
    static readonly core: Profile = new Profile("core", [], []);
    /** Strict CommonMark 0.31.2. */
    static readonly commonMark: Profile = new Profile("commonMark", [], []);

    private constructor(
        readonly base: ProfileBase,
        readonly enable: readonly Feature[],
        readonly disable: readonly Feature[]
    ) {}

    /** This profile with `features` added to its base. */
    enabling(...features: readonly Feature[]): Profile {
        return new Profile(this.base, [...new Set([...this.enable, ...features])], this.disable);
    }

    /** This profile with `features` removed from its base. */
    disabling(...features: readonly Feature[]): Profile {
        return new Profile(this.base, this.enable, [...new Set([...this.disable, ...features])]);
    }
}

const codesOf = (profile: Profile): { base: number; enable: readonly Feature[]; disable: readonly Feature[] } => ({
    base: profile.base === "core" ? 0 : 1,
    enable: profile.enable,
    disable: profile.disable
});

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
 */
export type Cause = "text" | "structure" | "reference";

/** Which shell field of an enclosing container changed in a `ContainerDelta`. */
export type ShellField = "anchor" | "attributes" | "callout" | "codeInfo" | "closed" | "tight" | "columns" | "level";

/** One container shell whose properties changed without invalidating untouched interior tiles. */
export interface ContainerDelta {
    readonly openerOwner: number;
    readonly bounds: Bounds;
    readonly depth: number;
    readonly alteredFields: readonly ShellField[];
}

/** One changed tile. `before` is `null` for an inserted tile and `after` is
 * `null` for a removed one. `touchedParts` lists the disjoint sub-ranges of
 * `after` that do not read as they did: `Snapshot.tileNodesIn` and
 * `Snapshot.tileTokensIn` read them alone, and what the tile holds outside them
 * reads as it did, but for where it is. All are in the session's `TextUnit`. */
export interface TileDelta {
    readonly owner: number;
    readonly before: Bounds | null;
    readonly after: Bounds | null;
    readonly touchedParts: readonly Bounds[];
    readonly causes: readonly Cause[];
}

/**
 * What `Session.applyEdits` committed: the text edits, every tile that is
 * not what it was (ordered by new position, then old), and every enclosing
 * container whose shell fields changed. A tile that is not listed is unchanged
 * except for the shift `textEdits` gives.
 */
export interface EditDiff {
    readonly baseRevision: number;
    readonly newRevision: number;
    readonly textEdits: readonly CommittedEdit[];
    readonly tiles: readonly TileDelta[];
    readonly containers: readonly ContainerDelta[];
}

/** Options when opening an incremental `Session`. */
export interface SessionOptions {
    readonly unit?: TextUnit;
    /** The dialect to read; `Profile.core` when absent. */
    readonly profile?: Profile;
}

/** Options when applying a batch of edits to a `Session`. */
export interface ApplyEditsOptions {
    readonly baseRevision?: number;
}

const sessionRegistry = new FinalizationRegistry<number>((handle) => {
    closeSession(handle);
});

const heldRegistry = new FinalizationRegistry<number>((held) => {
    releaseHeld(held);
});

/**
 * One revision of a `Session`, held. It stays as it is while the session is
 * edited and after the session is closed, so a reader of it never sees a
 * later edit. Every offset it takes and returns is in the session's
 * `TextUnit`, but for the `span` of a node, which is a range of the UTF-8
 * source wherever the node is from (`Snapshot.unitAt` gives it in the
 * unit). A tile is a run of whole lines that the session reads as one: the
 * tiles of a revision partition its text.
 */
export class Snapshot {
    private held: number;

    /** @internal */
    constructor(
        held: number,
        readonly unit: TextUnit
    ) {
        this.held = held;
        heldRegistry.register(this, held, this);
    }

    /** The revision this snapshot is of. */
    get revision(): number {
        return heldRevision(this.requireOpen());
    }

    /** How many tiles the revision has. */
    get tileCount(): number {
        return heldTileCount(this.requireOpen());
    }

    /** Materializes the revision's canonical `Document`. */
    document(): Document {
        return heldDocument(this.requireOpen(), this.unit);
    }

    /** The revision's full source string. */
    text(): string {
        return heldText(this.requireOpen());
    }

    /** The index of the tile that holds `offset`: the last tile for the end
     * of the text, and `null` past it, inside a character, or in an empty
     * text. */
    tileAt(offset: number): number | null {
        return heldTileAt(this.requireOpen(), offset);
    }

    /** The offset in the session's `TextUnit` of the byte at `offset` of the
     * UTF-8 source, which is what a `Markup.span` counts: the end of the text
     * for its length in bytes, and `null` past it or inside a character. The
     * span of a node of `document()` or of `tileNodes()` is where the node is
     * in the unit from `unitAt(span.start)` to `unitAt(span.end)`. */
    unitAt(offset: number): number | null {
        return heldUnitAt(this.requireOpen(), offset);
    }

    /** The index of the tile of `owner`, as a `TileDelta` names it, or `null`
     * when the revision has none. */
    tileOf(owner: number): number | null {
        return heldTileOf(this.requireOpen(), owner);
    }

    /** The tokens of tile `tile`, which partition it, in source order. */
    tileTokens(tile: number): readonly Token[] {
        return heldTileTokens(this.requireOpen(), this.tile(tile));
    }

    /** What tile `tile` adds to the document. */
    tileNodes(tile: number): TileNodes {
        return heldTileNodes(this.requireOpen(), this.tile(tile), this.unit);
    }

    /** The tokens of the part of tile `tile` that `tileNodesIn` reads for
     * `bounds`, which partition that part, in source order. A partner that
     * is a token is an index among these. */
    tileTokensIn(tile: number, bounds: Bounds): readonly Token[] {
        return heldTileTokens(this.requireOpen(), this.tile(tile), this.part(bounds));
    }

    /** What a part of tile `tile` adds to the document: the least part that
     * is read alone and holds `bounds`, which are in the tile. Its `bounds`
     * tell which part that is, and its `path` what is around it: the
     * containers of the tile, and each node of the tile that the part is
     * inside. Cost follows the part, not the tile. */
    tileNodesIn(tile: number, bounds: Bounds): TileNodes {
        return heldTileNodes(this.requireOpen(), this.tile(tile), this.unit, this.part(bounds));
    }

    /** The delimiter that token `token` of tile `tile` pairs with, as a tile
     * and an index among that tile's tokens, or `null` when it pairs with
     * none. */
    partnerOf(tile: number, token: number): { readonly tile: number; readonly token: number } | null {
        return heldPartnerOf(this.requireOpen(), this.tile(tile), this.tile(token));
    }

    /** The whole of the container at index `depth` of the path of tile
     * `tile`, or `null` when there is none. */
    containerBounds(tile: number, depth: number): Bounds | null {
        if (!Number.isSafeInteger(depth) || depth < 0 || depth > 0xffff) return null;
        return heldContainerBounds(this.requireOpen(), this.tile(tile), depth);
    }

    /** Zero-based table column index of the cell containing `offset` inside
     * `tile`, or `null` when `offset` is not inside a table cell of `tile`. */
    cellColumnAt(tile: number, offset: number): number | null {
        const held = this.requireOpen();
        if (!Number.isSafeInteger(tile) || tile < 0 || tile >= 0xffff_ffff) return null;
        return heldCellColumnAt(held, tile, offset);
    }

    /** Full column alignment list of the enclosing table when `tile` belongs
     * to a table, or `null` when `tile` is not in a table. */
    tableColumns(tile: number): readonly TableColumn[] | null {
        return heldTableColumns(this.requireOpen(), this.tile(tile))?.columns ?? null;
    }

    /** Starting zero-based column index and column alignment slice for the
     * part of `tile` read around `bounds`, or `null` when not in a table. */
    partTableColumns(tile: number, bounds: Bounds): PartTableColumns | null {
        return heldTableColumns(this.requireOpen(), this.tile(tile), this.part(bounds));
    }

    /** Releases the held revision. Idempotent. */
    close(): void {
        if (this.held !== 0) {
            heldRegistry.unregister(this);
            releaseHeld(this.held);
            this.held = 0;
        }
    }

    /** `index` as the `u32` the reader takes; one that is no index is out of bounds. */
    private tile(index: number): number {
        if (!Number.isSafeInteger(index) || index < 0 || index >= 0xffff_ffff) {
            throw new MarkdownCoreError("outOfBounds");
        }
        return index;
    }

    /** `bounds` as the two `u32` the reader takes; ones that are no offsets are out of bounds. */
    private part(bounds: Bounds): Bounds {
        return { start: this.tile(bounds.start), end: this.tile(bounds.end) };
    }

    private requireOpen(): number {
        if (this.held === 0) throw new MarkdownCoreError("sessionClosed");
        return this.held;
    }
}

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
        this.handle = options?.profile
            ? openSessionWithProfile(source, unit, codesOf(options.profile))
            : openSession(source, unit);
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

    /**
     * Reads the whole document again under `profile`, and returns the
     * committed `EditDiff`, in which every tile goes and comes. A profile
     * that reads as the current one commits nothing.
     */
    setProfile(profile: Profile, options?: ApplyEditsOptions): EditDiff {
        const handle = this.requireOpen();
        const baseRevision = options?.baseRevision ?? sessionRevision(handle);
        return switchSessionProfile(handle, baseRevision, codesOf(profile));
    }

    /** Holds the current revision, in constant time. */
    snapshot(): Snapshot {
        return new Snapshot(holdSession(this.requireOpen()), this.unit);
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
