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
    /** Writes the session to the `u32` at `outSession` and returns 0, or
     * writes 0 there and returns a failure message. */
    markdown_core_session_open_with_profile(
        source: number,
        length: number,
        unit: number,
        base: number,
        enable: number,
        enableCount: number,
        disable: number,
        disableCount: number,
        outSession: number
    ): number;
    markdown_core_session_set_profile(
        session: number,
        baseRevision: bigint,
        base: number,
        enable: number,
        enableCount: number,
        disable: number,
        disableCount: number
    ): number;
    markdown_core_session_snapshot(session: number): number;
    markdown_core_snapshot_close(held: number): void;
    markdown_core_snapshot_revision(held: number): bigint;
    markdown_core_snapshot_document(held: number): number;
    markdown_core_snapshot_text(held: number): number;
    markdown_core_snapshot_tile_count(held: number): number;
    markdown_core_snapshot_tile_at(held: number, offset: number): number;
    markdown_core_snapshot_tile_of(held: number, owner: bigint): number;
    markdown_core_snapshot_unit_at(held: number, offset: number): number;
    markdown_core_snapshot_tile_tokens(held: number, tile: number): number;
    markdown_core_snapshot_tile_nodes(held: number, tile: number): number;
    markdown_core_snapshot_tile_tokens_in(held: number, tile: number, start: number, end: number): number;
    markdown_core_snapshot_tile_nodes_in(held: number, tile: number, start: number, end: number): number;
    markdown_core_snapshot_partner_of(held: number, tile: number, token: number): bigint;
    markdown_core_snapshot_container_bounds(held: number, tile: number, depth: number): bigint;
    markdown_core_snapshot_cell_column_at(held: number, tile: number, offset: number): number;
    markdown_core_snapshot_table_columns(held: number, tile: number): number;
    markdown_core_snapshot_part_table_columns(held: number, tile: number, start: number, end: number): number;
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
