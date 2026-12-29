import type { Document } from "../markup/document.js";
import type { TableColumn } from "../markup/table.js";
import type { Bounds, TextUnit } from "../markup/values.js";
import type { Cause, CommittedEdit, ContainerDelta, Edit, EditDiff, ShellField, TileDelta } from "../session.js";
import { MarkdownCoreError } from "../common/markdown-core-error.js";
import { Decoder, failure, flows, lengthOffset, statusOffset } from "../wire/node-decoder.js";
import { featureNames, type Feature } from "../feature.js";
import type {
    MarkRole,
    MarkState,
    PartTableColumns,
    Partner,
    Token,
    TokenClass,
    TokenOwner,
    TileNodes
} from "../tiles.js";
import { native, type NativeExports } from "./native.js";

const utf8Encoder = new TextEncoder();
const utf8Decoder = new TextDecoder("utf-8", { ignoreBOM: true });

export function parseDocument(source: string, unit: TextUnit): Document {
    return parseDocumentWithNative(native, source, unit);
}

/** Internal dependency boundary used to verify terminal native failures. */
export function parseDocumentWithNative(nativeExports: NativeExports, source: string, unit: TextUnit): Document {
    const bytes = utf8Encoder.encode(source);
    const region = allocateBytes(nativeExports, bytes);
    try {
        return decodeMessage(nativeExports, nativeExports.markdown_core_wire_parse(region, bytes.length), unit);
    } finally {
        nativeExports.markdown_core_release(region, bytes.length);
    }
}

export function openSession(source: string, unit: TextUnit): number {
    const bytes = utf8Encoder.encode(source);
    const region = allocateBytes(native, bytes);
    try {
        const unitCode = unit === "utf8" ? 0 : 1;
        const handle = native.markdown_core_session_open(region, bytes.length, unitCode);
        if (!handle) throw new MarkdownCoreError("allocationFailed");
        return handle;
    } finally {
        native.markdown_core_release(region, bytes.length);
    }
}

/** A profile as the C ABI names one: a base code and two lists of feature codes. */
export interface ProfileCodes {
    readonly base: number;
    readonly enable: readonly Feature[];
    readonly disable: readonly Feature[];
}

/** The codes of `enable` then of `disable`, as `u16`, in one region the
 * caller releases with `markdown_core_release` and `size`. */
function allocateCodes(profile: ProfileCodes): { region: number; size: number; disable: number } {
    const codes = [...profile.enable, ...profile.disable].map((name) => featureNames.indexOf(name));
    const bytes = new Uint8Array(codes.length * 2);
    const view = new DataView(bytes.buffer);
    codes.forEach((code, index) => {
        view.setUint16(index * 2, code, true);
    });
    const region = allocateBytes(native, bytes);
    return { region, size: bytes.length, disable: region + profile.enable.length * 2 };
}

export function openSessionWithProfile(source: string, unit: TextUnit, profile: ProfileCodes): number {
    const bytes = utf8Encoder.encode(source);
    // Each region is released whichever of the later ones is refused.
    let region = 0;
    let codes: { region: number; size: number; disable: number } | undefined;
    let out = 0;
    try {
        region = allocateBytes(native, bytes);
        codes = allocateCodes(profile);
        out = native.markdown_core_alloc(4);
        if (!out) throw new MarkdownCoreError("allocationFailed");
        const message = native.markdown_core_session_open_with_profile(
            region,
            bytes.length,
            unit === "utf8" ? 0 : 1,
            profile.base,
            codes.region,
            profile.enable.length,
            codes.disable,
            profile.disable.length,
            out
        );
        if (message) throwFailure(native, message);
        const handle = new DataView(native.memory.buffer).getUint32(out, true);
        if (!handle) throw new MarkdownCoreError("allocationFailed");
        return handle;
    } finally {
        if (out) native.markdown_core_release(out, 4);
        if (codes) native.markdown_core_release(codes.region, codes.size);
        if (region) native.markdown_core_release(region, bytes.length);
    }
}

export function switchSessionProfile(handle: number, baseRevision: number, profile: ProfileCodes): EditDiff {
    if (!Number.isSafeInteger(baseRevision) || baseRevision < 0) {
        throw new MarkdownCoreError("staleRevision");
    }
    const codes = allocateCodes(profile);
    try {
        return decodeDiffMessage(
            native,
            native.markdown_core_session_set_profile(
                handle,
                BigInt(baseRevision),
                profile.base,
                codes.region,
                profile.enable.length,
                codes.disable,
                profile.disable.length
            )
        );
    } finally {
        native.markdown_core_release(codes.region, codes.size);
    }
}

/** Releases the failure message at `message` and throws its error. */
function throwFailure(nativeExports: NativeExports, message: number): never {
    try {
        const length = new DataView(nativeExports.memory.buffer).getUint32(message + lengthOffset, true);
        throw failure(new DataView(nativeExports.memory.buffer, message, length), statusOffset + 1);
    } finally {
        nativeExports.markdown_core_wire_free(message);
    }
}

export function holdSession(handle: number): number {
    const held = native.markdown_core_session_snapshot(handle);
    if (!held) throw new MarkdownCoreError("allocationFailed");
    return held;
}

export function releaseHeld(held: number): void {
    native.markdown_core_snapshot_close(held);
}

export function heldRevision(held: number): number {
    return Number(native.markdown_core_snapshot_revision(held));
}

export function heldDocument(held: number, unit: TextUnit): Document {
    return decodeMessage(native, native.markdown_core_snapshot_document(held), unit);
}

export function heldText(held: number): string {
    return decodeTextMessage(native, native.markdown_core_snapshot_text(held));
}

export function heldTileCount(held: number): number {
    return native.markdown_core_snapshot_tile_count(held) >>> 0;
}

const none32 = 0xffff_ffff;
const none64 = 0xffff_ffff_ffff_ffffn;

/** An index the C ABI returned, or `null` for its `UINT32_MAX`. */
function index32(value: number): number | null {
    return value >>> 0 === none32 ? null : value >>> 0;
}

export function heldTileAt(held: number, offset: number): number | null {
    if (!Number.isSafeInteger(offset) || offset < 0 || offset >= none32) return null;
    return index32(native.markdown_core_snapshot_tile_at(held, offset));
}

/** The offset in the session's unit of byte `offset` of the UTF-8 source. */
export function heldUnitAt(held: number, offset: number): number | null {
    if (!Number.isSafeInteger(offset) || offset < 0 || offset >= none32) return null;
    return index32(native.markdown_core_snapshot_unit_at(held, offset));
}

export function heldTileOf(held: number, owner: number): number | null {
    if (!Number.isSafeInteger(owner) || owner < 0) return null;
    return index32(native.markdown_core_snapshot_tile_of(held, BigInt(owner)));
}

/** The two `u32` halves of a packed answer, or `null` for `UINT64_MAX`. */
function halves(value: bigint): [number, number] | null {
    const packed = BigInt.asUintN(64, value);
    return packed === none64 ? null : [Number(packed >> 32n), Number(packed & 0xffff_ffffn)];
}

export function heldPartnerOf(held: number, tile: number, token: number): { tile: number; token: number } | null {
    const found = halves(native.markdown_core_snapshot_partner_of(held, tile, token));
    return found && { tile: found[0], token: found[1] };
}

export function heldContainerBounds(held: number, tile: number, depth: number): Bounds | null {
    const found = halves(native.markdown_core_snapshot_container_bounds(held, tile, depth));
    return found && { start: found[0], end: found[1] };
}

const tokenClasses: readonly TokenClass[] = ["content", "delimiter", "prefix", "space", "literal"];
const markRoles: readonly MarkRole[] = ["open", "close", "inner"];
const markStates: readonly MarkState[] = ["paired", "unclosed", "unmatched", "unresolved"];

/** The tokens of tile `tile`, or of the part of it that is read for `part`
 * (status 4). */
export function heldTileTokens(held: number, tile: number, part?: Bounds): Token[] {
    const message = part
        ? native.markdown_core_snapshot_tile_tokens_in(held, tile, part.start, part.end)
        : native.markdown_core_snapshot_tile_tokens(held, tile);
    if (!message) throw new MarkdownCoreError("allocationFailed");
    try {
        const length = new DataView(native.memory.buffer).getUint32(message + lengthOffset, true);
        const view = new DataView(native.memory.buffer, message, length);
        let offset = statusOffset + 1;
        if (view.getUint8(statusOffset) === 1) throw failure(view, offset);
        const u8 = (): number => {
            offset += 1;
            return view.getUint8(offset - 1);
        };
        const u32 = (): number => {
            offset += 4;
            return view.getUint32(offset - 4, true);
        };
        const bounds = (): Bounds => ({ start: u32(), end: u32() });
        bounds();
        const tokens: Token[] = [];
        for (let left = u32(); left > 0; left -= 1) {
            const place = bounds();
            const kind = tokenClasses[u8()]!;
            let mark = null;
            if (kind === "delimiter") {
                const role = markRoles[u8()]!;
                const state = markStates[u8()]!;
                const partners: readonly (() => Partner | null)[] = [
                    () => null,
                    () => ({ kind: "local", token: u32() }),
                    () => ({ kind: "container", depth: u32() }),
                    () => ({ kind: "apart" })
                ];
                mark = { role, state, partner: partners[u8()]!() };
            }
            const owners: readonly (() => TokenOwner)[] = [
                () => ({ kind: "node", ordinal: u32() }),
                () => ({ kind: "container", depth: u32() }),
                () => ({ kind: "tile" })
            ];
            tokens.push({ bounds: place, class: kind, mark, owner: owners[u8()]!() });
        }
        return tokens;
    } finally {
        native.markdown_core_wire_free(message);
    }
}

/** What tile `tile`, or the part of it that is read for `part`, adds to the
 * document (status 5). */
export function heldTileNodes(held: number, tile: number, unit: TextUnit, part?: Bounds): TileNodes {
    const message = part
        ? native.markdown_core_snapshot_tile_nodes_in(held, tile, part.start, part.end)
        : native.markdown_core_snapshot_tile_nodes(held, tile);
    if (!message) throw new MarkdownCoreError("allocationFailed");
    try {
        const length = new DataView(native.memory.buffer).getUint32(message + lengthOffset, true);
        return new Decoder(new Uint8Array(native.memory.buffer, message, length), unit).decodeTile();
    } finally {
        native.markdown_core_wire_free(message);
    }
}

/** Zero-based table column index of the cell holding `offset` inside `tile`, or `null`. */
export function heldCellColumnAt(held: number, tile: number, offset: number): number | null {
    if (!Number.isSafeInteger(offset) || offset < 0 || offset >= none32) return null;
    return index32(native.markdown_core_snapshot_cell_column_at(held, tile, offset));
}

/** Table column alignments for `tile` or for the part read around `part` (status 6). */
export function heldTableColumns(held: number, tile: number, part?: Bounds): PartTableColumns | null {
    const message = part
        ? native.markdown_core_snapshot_part_table_columns(held, tile, part.start, part.end)
        : native.markdown_core_snapshot_table_columns(held, tile);
    if (!message) throw new MarkdownCoreError("allocationFailed");
    try {
        const length = new DataView(native.memory.buffer).getUint32(message + lengthOffset, true);
        const view = new DataView(native.memory.buffer, message, length);
        let offset = statusOffset + 1;
        if (view.getUint8(statusOffset) === 1) throw failure(view, offset);
        const present = view.getUint8(offset);
        offset += 1;
        if (present === 0) return null;
        const startColumn = view.getUint32(offset, true);
        offset += 4;
        const count = view.getUint32(offset, true);
        offset += 4;
        const columns: TableColumn[] = [];
        for (let index = 0; index < count; index += 1) {
            const flow = flows[view.getUint8(offset)]!;
            offset += 1;
            columns.push({ flow });
        }
        return { startColumn, columns };
    } finally {
        native.markdown_core_wire_free(message);
    }
}

export function closeSession(handle: number): void {
    native.markdown_core_session_close(handle);
}

export function sessionRevision(handle: number): number {
    return Number(native.markdown_core_session_revision(handle));
}

export function applySessionEdits(handle: number, baseRevision: number, edits: readonly Edit[]): EditDiff {
    if (!Number.isSafeInteger(baseRevision) || baseRevision < 0) {
        throw new MarkdownCoreError("staleRevision");
    }
    const encodedTexts: Uint8Array[] = [];
    let totalBytes = 4;
    for (const edit of edits) {
        if (!Number.isSafeInteger(edit.start) || !Number.isSafeInteger(edit.end) || edit.start < 0 || edit.end < 0) {
            throw new MarkdownCoreError("outOfBounds");
        }
        const textBytes = utf8Encoder.encode(edit.text);
        encodedTexts.push(textBytes);
        totalBytes += 20 + textBytes.length;
    }
    const payload = new Uint8Array(totalBytes);
    const view = new DataView(payload.buffer);
    view.setUint32(0, edits.length, true);
    let cursor = 4;
    for (let index = 0; index < edits.length; index += 1) {
        const edit = edits[index]!;
        const textBytes = encodedTexts[index]!;
        view.setBigUint64(cursor, BigInt(edit.start), true);
        view.setBigUint64(cursor + 8, BigInt(edit.end), true);
        view.setUint32(cursor + 16, textBytes.length, true);
        payload.set(textBytes, cursor + 20);
        cursor += 20 + textBytes.length;
    }

    const region = allocateBytes(native, payload);
    try {
        const message = native.markdown_core_session_edit(handle, BigInt(baseRevision), region, payload.length);
        return decodeDiffMessage(native, message);
    } finally {
        native.markdown_core_release(region, payload.length);
    }
}

export function sessionDocument(handle: number, unit: TextUnit): Document {
    return decodeMessage(native, native.markdown_core_session_document(handle), unit);
}

export function sessionText(handle: number): string {
    return decodeTextMessage(native, native.markdown_core_session_text(handle));
}

/** Decodes and releases one owned message: the document it carries, or its
 * failure thrown as a `MarkdownCoreError`. Zero is a message that could not
 * be allocated. */
export function decodeMessage(nativeExports: NativeExports, message: number, unit: TextUnit): Document {
    if (!message) throw new MarkdownCoreError("allocationFailed");
    try {
        // A call may grow memory, which detaches every pre-call view. Take
        // fresh views, then decode in place without another Wasm call. No
        // view escapes this try.
        const length = new DataView(nativeExports.memory.buffer).getUint32(message + lengthOffset, true);
        return new Decoder(new Uint8Array(nativeExports.memory.buffer, message, length), unit).decode();
    } finally {
        nativeExports.markdown_core_wire_free(message);
    }
}

/** The causes of a tile delta, by bit of the wire's cause set. */
const causeNames: readonly Cause[] = ["text", "structure", "reference"];

/** The altered shell fields of a container delta, by bit of the wire's field set. */
const shellFieldNames: readonly ShellField[] = [
    "anchor",
    "attributes",
    "callout",
    "codeInfo",
    "closed",
    "tight",
    "columns",
    "level"
];

function decodeDiffMessage(nativeExports: NativeExports, message: number): EditDiff {
    if (!message) throw new MarkdownCoreError("allocationFailed");
    try {
        const length = new DataView(nativeExports.memory.buffer).getUint32(message + lengthOffset, true);
        const view = new DataView(nativeExports.memory.buffer, message, length);
        let offset = statusOffset;
        const status = view.getUint8(offset);
        offset += 1;
        if (status === 1) {
            throw failure(view, offset);
        }
        const readU16 = (): number => {
            const value = view.getUint16(offset, true);
            offset += 2;
            return value;
        };
        const readU32 = (): number => {
            const value = view.getUint32(offset, true);
            offset += 4;
            return value;
        };
        const readU64 = (): number => {
            const value = Number(view.getBigUint64(offset, true));
            offset += 8;
            return value;
        };
        const readBounds = (): Bounds => ({ start: readU32(), end: readU32() });
        const readBool = (): boolean => {
            const value = view.getUint8(offset);
            offset += 1;
            return value !== 0;
        };

        const baseRevision = readU64();
        const newRevision = readU64();
        const editCount = readU32();
        const textEdits: CommittedEdit[] = [];
        for (let index = 0; index < editCount; index += 1) {
            textEdits.push({ oldRange: readBounds(), newRange: readBounds() });
        }
        const tileCount = readU32();
        const tiles: TileDelta[] = [];
        for (let index = 0; index < tileCount; index += 1) {
            const owner = readU64();
            const before = readBool() ? readBounds() : null;
            const here = readBool();
            const after = here ? readBounds() : null;
            const touchedParts: Bounds[] = [];
            if (here) {
                const partCount = readU32();
                for (let partIndex = 0; partIndex < partCount; partIndex += 1) {
                    touchedParts.push(readBounds());
                }
            }
            const bits = view.getUint8(offset);
            offset += 1;
            const causes = causeNames.filter((_, place) => (bits & (1 << place)) !== 0);
            tiles.push({ owner, before, after, touchedParts, causes });
        }
        const containerCount = readU32();
        const containers: ContainerDelta[] = [];
        for (let index = 0; index < containerCount; index += 1) {
            const openerOwner = readU64();
            const bounds = readBounds();
            const depth = readU16();
            const bits = view.getUint8(offset);
            offset += 1;
            const alteredFields = shellFieldNames.filter((_, place) => (bits & (1 << place)) !== 0);
            containers.push({ openerOwner, bounds, depth, alteredFields });
        }
        return { baseRevision, newRevision, textEdits, tiles, containers };
    } finally {
        nativeExports.markdown_core_wire_free(message);
    }
}

function decodeTextMessage(nativeExports: NativeExports, message: number): string {
    if (!message) throw new MarkdownCoreError("allocationFailed");
    try {
        const length = new DataView(nativeExports.memory.buffer).getUint32(message + lengthOffset, true);
        const view = new DataView(nativeExports.memory.buffer, message, length);
        const status = view.getUint8(statusOffset);
        if (status === 1) {
            throw failure(view, statusOffset + 1);
        }
        const byteLength = view.getUint32(statusOffset + 1, true);
        return utf8Decoder.decode(new Uint8Array(nativeExports.memory.buffer, message + statusOffset + 5, byteLength));
    } finally {
        nativeExports.markdown_core_wire_free(message);
    }
}

/** `bytes` copied into a region of the module's memory, which the caller
 * releases with `markdown_core_release` and the same length. */
export function allocateBytes(nativeExports: NativeExports, bytes: Uint8Array): number {
    const region = nativeExports.markdown_core_alloc(bytes.length);
    if (!region) throw new MarkdownCoreError("allocationFailed");
    new Uint8Array(nativeExports.memory.buffer, region, bytes.length).set(bytes);
    return region;
}
