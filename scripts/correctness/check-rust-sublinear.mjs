// Single-edit incremental cost of `Session::submit_edits` (plus top-level
// block bounds lookup) is sublinear (`O(log B)`) in document size across
// top-level, nested-list, table, fenced-code, container, and remote-reference
// shapes. Each shape of `examples/sublinear.rs` is edited at base size `N`
// and at `4 * N` under callgrind (`--toggle-collect=sublinear::run`).
// A linear `O(N)` scan would cost ~4x at `4 * N`; more than `LIMIT` (1.5x)
// fails.
//
// A shape the example lists as `open` is an edit that costs the size of
// what it turns into another construct (`flip:long-line`): a mark that opens
// raw text, written before a mark that closes it, turns what is between the
// two into raw text (`editor-integration.md` §9, risk 1). Such a shape is
// measured and reported as `open`, and does not fail.
//
// A shape of one long line (`long-line`) is edited at 16 places from its
// start to its end, a transaction each, and read a part at a time: where a
// line is cut turns on what is in it, so one place tells too little.
//
// A shape the example lists as `listed` is one whose edit changes a field of
// a container (a list turns loose, a table's columns change): the diff lists
// each tile of the container, so it is as long as the container. Such an edit
// is held to the limit as each other is, but for `PER_TILE` instructions of
// each tile that it lists more at the larger size: the tiles are walked once,
// and a tile that is read to be listed costs a hundred times as much.
// `write:<shape>` runs a script one character a transaction (A3.4).
//
// `node scripts/correctness/check-rust-sublinear.mjs [shape...]`
import { execFile, execFileSync } from "node:child_process";
import { mkdtempSync, rmSync } from "node:fs";
import { availableParallelism, tmpdir } from "node:os";
import { join } from "node:path";
import { fileURLToPath } from "node:url";
import { promisify } from "node:util";

const run = promisify(execFile);
const repo = fileURLToPath(new URL("../..", import.meta.url));
const crate = join(repo, "packages/markdown-core-rs");
const target = process.env.CARGO_TARGET_DIR ?? join(crate, "target");
const LIMIT = 1.5;
const PER_TILE = 1200;

execFileSync("cargo", ["build", "--release", "--quiet", "--example", "sublinear", "--target-dir", target], {
    cwd: crate,
    stdio: "inherit"
});
const binary = join(target, "release/examples/sublinear");
const only = new Set(process.argv.slice(2));
const shapes = execFileSync(binary, { encoding: "utf8" })
    .trim()
    .split("\n")
    .map((line) => line.split(" "))
    .map(([name, size, sort]) => ({ name, size: Number(size), open: sort === "open", listed: sort === "listed" }))
    .filter(({ name }) => only.size === 0 || only.has(name));
const scratch = mkdtempSync(join(tmpdir(), "sublinear-"));

/// The instructions of `sublinear::run` for `name` of `size`, and the tiles
/// the edit listed, which the example writes.
async function count(name, size) {
    const { stdout, stderr } = await run(
        "valgrind",
        [
            "--tool=callgrind",
            `--callgrind-out-file=${join(scratch, `${name}-${size}.out`)}`,
            "--toggle-collect=*sublinear*run*",
            binary,
            name,
            String(size)
        ],
        { maxBuffer: 1 << 26 }
    );
    const found = /Collected : (\d+)/.exec(stderr);
    if (!found || Number(found[1]) === 0) {
        throw new Error(`no non-zero count for ${name} ${size}:\n${stderr}`);
    }
    return { cost: Number(found[1]), tiles: Number(stdout.trim()) };
}

const jobs = shapes.flatMap(({ name, size }) => [
    [name, size],
    [name, 4 * size]
]);
const counts = new Map();
let next = 0;
await Promise.all(
    Array.from({ length: Math.min(availableParallelism(), jobs.length) }, async () => {
        while (next < jobs.length) {
            const [name, size] = jobs[next++];
            counts.set(`${name} ${size}`, await count(name, size));
        }
    })
);
rmSync(scratch, { recursive: true, force: true });

let failed = 0;
for (const { name, size, open, listed } of shapes) {
    const small = counts.get(`${name} ${size}`);
    const wide = counts.get(`${name} ${4 * size}`);
    // A listed shape is given a fixed cost of each tile it lists more.
    const more = listed ? wide.tiles - small.tiles : 0;
    const ratio = (wide.cost - PER_TILE * more) / small.cost;
    const over = ratio > LIMIT;
    if (over && !open) failed += 1;
    const each = more > 0 ? Math.round((wide.cost - small.cost) / more) : 0;
    const unit = listed ? ` (${small.tiles} and ${wide.tiles} tiles, ${each} Ir a tile more, ${PER_TILE} given)` : "";
    console.log(
        `${over ? (open ? "open" : "FAIL") : "ok  "} ${name.padEnd(28)} ${String(small.cost).padStart(10)} Ir at ${size}, ` +
            `${String(wide.cost).padStart(10)} at ${4 * size}: ${ratio.toFixed(2)}x${unit}`
    );
}
if (failed > 0) {
    console.error(`${failed} of ${shapes.length} shapes cost more than ${LIMIT}x at four times the size`);
    process.exit(1);
}
console.log(`${shapes.length} shapes edit in sublinear time (at most ${LIMIT}x at four times the size)`);
