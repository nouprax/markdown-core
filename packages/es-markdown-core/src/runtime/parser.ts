import type { Document } from "../markup/document.js";
import type { TextUnit } from "../markup/values.js";
import { MarkdownCoreError } from "../common/markdown-core-error.js";
import { Decoder, lengthOffset } from "../wire/node-decoder.js";
import { native, type NativeExports } from "./native.js";

const utf8Encoder = new TextEncoder();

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

/** `bytes` copied into a region of the module's memory, which the caller
 * releases with `markdown_core_release` and the same length. */
export function allocateBytes(nativeExports: NativeExports, bytes: Uint8Array): number {
    const region = nativeExports.markdown_core_alloc(bytes.length);
    if (!region) throw new MarkdownCoreError("allocationFailed");
    new Uint8Array(nativeExports.memory.buffer, region, bytes.length).set(bytes);
    return region;
}
