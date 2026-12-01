export interface NativeExports extends WebAssembly.Exports {
    readonly memory: WebAssembly.Memory;
    /** A region of `size` bytes for a source, released with the same size. */
    markdown_core_alloc(size: number): number;
    markdown_core_release(region: number, size: number): void;
    /** Parses the one dialect and returns one owned MCB4 message. A failed
     * parse is a failure message carrying its status. */
    markdown_core_wire_parse(source: number, length: number): number;
    markdown_core_wire_free(message: number): void;
    markdown_core_session_open(source: number, length: number, unit: number): number;
    markdown_core_session_close(session: number): void;
    markdown_core_session_revision(session: number): bigint;
    markdown_core_session_edit(session: number, baseRevision: bigint, edits: number, length: number): number;
    markdown_core_session_document(session: number): number;
    markdown_core_session_text(session: number): number;
}

const wasmURL = new URL("../markdown-core.wasm", import.meta.url);

async function loadWasm(): Promise<WebAssembly.Instance> {
    let bytes: BufferSource;
    if (wasmURL.protocol === "file:") {
        const nodeFileSystem = "node:fs/promises";
        const fileSystem = (await import(nodeFileSystem)) as {
            readFile(url: URL): Promise<Uint8Array>;
        };
        bytes = Uint8Array.from(await fileSystem.readFile(wasmURL)).buffer;
    } else {
        const response = await fetch(wasmURL);
        if (!response.ok) throw new Error(`failed to load Markdown Core WASM: ${response.status}`);
        bytes = await response.arrayBuffer();
    }
    // The module imports nothing: its heap grows inside its own memory, and a
    // grown memory detaches every view of `memory.buffer`, so no view is held
    // across a call into WebAssembly.
    return (await WebAssembly.instantiate(bytes, {})).instance;
}

// Top-level initialization keeps Document.parse synchronous in Node and browsers.
const instance = await loadWasm();
export const native = instance.exports as NativeExports;
