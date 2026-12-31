// Single-edit incremental cost of `Session::submit_edits` (plus top-level
// block bounds lookup) is sublinear (`O(log B)`) in document size across
// top-level, nested-list, table, fenced-code, container, and remote-reference
// shapes. Each shape of `examples/sublinear.rs` is edited at base size `N`
// and at `4 * N` under callgrind (`--toggle-collect=*sublinear*run*`).
// A linear `O(N)` scan would cost ~4x at `4 * N`; more than `LIMIT` (1.5x)
// fails.
//
// A shape of one long line (`spread`) is edited at 16 places from its start to
// its end, a transaction each, and gated on both total instructions and the
// worst single-position ratio (`max_k(Ir_k(4N) / Ir_k(N)) <= 1.5x`).
//
// A genuinely cascading shape (`cascade`, `|delta_parts| = Theta(N)`) verifies
// oracle-exact `EditDiff` tightness and gates instructions per changed part
// (`(Ir(4N) / parts(4N)) / (Ir(N) / parts(N)) <= 1.5x`).
//
// `write:<shape>` runs a script one character a transaction (A3.4).
//
// `node scripts/correctness/check-rust-sublinear.mjs [shape...]`
import { execFile, execFileSync } from "node:child_process";
import { existsSync, mkdtempSync, readFileSync, rmSync } from "node:fs";
import { availableParallelism, tmpdir } from "node:os";
import { join } from "node:path";
import { fileURLToPath } from "node:url";
import { promisify } from "node:util";

const run = promisify(execFile);
const repo = fileURLToPath(new URL("../..", import.meta.url));
const crate = join(repo, "packages/markdown-core-rs");
const target = process.env.CARGO_TARGET_DIR ?? join(repo, "target");
const LIMIT = 1.5;

const prebuilt = process.env.MARKDOWN_CORE_SUBLINEAR_BINARY;
if (!prebuilt) {
    execFileSync("cargo", ["build", "--release", "--quiet", "--example", "sublinear", "--target-dir", target], {
        cwd: crate,
        stdio: "inherit"
    });
}
const binary = prebuilt ?? join(target, "release/examples/sublinear");
const only = new Set(process.argv.slice(2));
const shapes = execFileSync(binary, { encoding: "utf8" })
    .trim()
    .split("\n")
    .map((line) => line.split(" "))
    .map(([name, size, sort]) => ({ name, size: Number(size), sort: sort ?? "" }))
    .filter(({ name }) => only.size === 0 || only.has(name));
const scratch = mkdtempSync(join(tmpdir(), "sublinear-"));

/// The instructions of `sublinear::run` for `name` of `size`, per-call step
/// dumps when `sort === "spread"`, and changed parts when `sort === "cascade"`.
async function count(name, size, sort) {
    const safe = name.replaceAll(/[^a-zA-Z0-9._-]/g, "_");
    const outBase = join(scratch, `${safe}-${size}.out`);
    const args = ["--tool=callgrind", `--callgrind-out-file=${outBase}`, "--toggle-collect=*sublinear*run*"];
    if (sort === "spread") {
        args.push("--zero-before=sublinear::run", "--dump-after=sublinear::run");
    }
    args.push(binary, name, String(size));
    const { stdout, stderr } = await run("valgrind", args, { maxBuffer: 1 << 26 });
    const found = /Collected : (\d+)/.exec(stderr);
    if (!found || Number(found[1]) === 0) {
        throw new Error(`no non-zero count for ${name} ${size}:\n${stderr}`);
    }
    const steps = [];
    if (sort === "spread") {
        for (let idx = 1; existsSync(`${outBase}.${idx}`); idx += 1) {
            const dump = readFileSync(`${outBase}.${idx}`, "utf8");
            const sum = /^summary:\s*(\d+)/m.exec(dump);
            if (!sum || Number(sum[1]) === 0) {
                throw new Error(`missing summary in ${outBase}.${idx}`);
            }
            steps.push(Number(sum[1]));
        }
        if (steps.length === 0) {
            throw new Error(`no per-step dumps produced for spread shape ${name} ${size}`);
        }
    }
    return {
        cost: Number(found[1]),
        parts: Number(stdout.trim() || "0"),
        steps
    };
}

const jobs = shapes.flatMap(({ name, size, sort }) => [
    [name, size, sort],
    [name, 4 * size, sort]
]);
const counts = new Map();
let next = 0;
await Promise.all(
    Array.from({ length: Math.min(availableParallelism(), jobs.length) }, async () => {
        while (next < jobs.length) {
            const [name, size, sort] = jobs[next++];
            counts.set(`${name} ${size}`, await count(name, size, sort));
        }
    })
);
rmSync(scratch, { recursive: true, force: true });

let failed = 0;
for (const { name, size, sort } of shapes) {
    const small = counts.get(`${name} ${size}`);
    const wide = counts.get(`${name} ${4 * size}`);
    let ratio = wide.cost / small.cost;
    let detail = "";
    let over;
    if (sort === "spread") {
        if (small.steps.length !== wide.steps.length) {
            throw new Error(`spread step count mismatch on ${name}: ${small.steps.length} vs ${wide.steps.length}`);
        }
        let maxStepRatio = 0;
        for (let idx = 0; idx < small.steps.length; idx += 1) {
            maxStepRatio = Math.max(maxStepRatio, wide.steps[idx] / small.steps[idx]);
        }
        over = ratio > LIMIT || maxStepRatio > LIMIT;
        detail = ` (max step ${maxStepRatio.toFixed(2)}x across ${small.steps.length} places)`;
    } else if (sort === "cascade" || sort === "deep-read") {
        const unit = sort === "deep-read" ? "node" : "part";
        if (small.parts <= 0 || wide.parts < 2 * small.parts) {
            over = true;
            detail = ` (invalid ${sort} ${unit}s: ${small.parts} -> ${wide.parts})`;
        } else {
            const smallPerUnit = small.cost / small.parts;
            const widePerUnit = wide.cost / wide.parts;
            ratio = widePerUnit / smallPerUnit;
            over = ratio > LIMIT;
            detail = ` (${Math.round(smallPerUnit)} -> ${Math.round(widePerUnit)} Ir/${unit} across ${small.parts} -> ${wide.parts} ${unit}s)`;
        }
    } else {
        over = ratio > LIMIT;
    }
    if (over) failed += 1;
    console.log(
        `${over ? "FAIL" : "ok  "} ${name.padEnd(34)} ${String(small.cost).padStart(10)} Ir at ${size}, ` +
            `${String(wide.cost).padStart(10)} at ${4 * size}: ${ratio.toFixed(2)}x${detail}`
    );
}
if (failed > 0) {
    console.error(`${failed} of ${shapes.length} shapes exceeded the ${LIMIT}x sublinear / per-part gate`);
    process.exit(1);
}
console.log(`${shapes.length} shapes edit within ${LIMIT}x at four times the size`);
