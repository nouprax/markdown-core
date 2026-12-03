import type { Document } from "../markup/document.js";
import type { Bounds, TextUnit } from "../markup/values.js";
import type { Cause, CommittedEdit, Edit, EditDiff, TileDelta } from "../session.js";
import { MarkdownCoreError } from "../common/markdown-core-error.js";
import { Decoder, errorCodes, lengthOffset, statusOffset } from "../wire/node-decoder.js";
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
const causeNames: readonly Cause[] = ["text", "structure", "reference", "container"];

function decodeDiffMessage(nativeExports: NativeExports, message: number): EditDiff {
    if (!message) throw new MarkdownCoreError("allocationFailed");
    try {
        const length = new DataView(nativeExports.memory.buffer).getUint32(message + lengthOffset, true);
        const view = new DataView(nativeExports.memory.buffer, message, length);
        let offset = statusOffset;
        const status = view.getUint8(offset);
        offset += 1;
        if (status === 1) {
            throw new MarkdownCoreError(errorCodes[view.getUint32(offset, true)] ?? "kindMismatch");
        }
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
            const old = readBool() ? readBounds() : null;
            const next = readBool() ? readBounds() : null;
            const bits = view.getUint8(offset);
            offset += 1;
            const causes = causeNames.filter((_, place) => (bits & (1 << place)) !== 0);
            tiles.push({ owner, old, new: next, causes });
        }
        return { baseRevision, newRevision, textEdits, tiles };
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
            throw new MarkdownCoreError(errorCodes[view.getUint32(statusOffset + 1, true)] ?? "kindMismatch");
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
