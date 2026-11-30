import { copyFile, mkdir, rm } from "node:fs/promises";
import { spawnSync } from "node:child_process";
import { fileURLToPath } from "node:url";
import path from "node:path";

const packageDirectory = path.resolve(fileURLToPath(new URL("..", import.meta.url)));
const root = path.resolve(packageDirectory, "../..");
const dist = path.join(packageDirectory, "dist");
const crate = path.join(root, "packages/markdown-core-rs");
const target = process.env.CARGO_TARGET_DIR ?? path.join(root, "build/rust");

await rm(dist, { recursive: true, force: true });
await mkdir(dist, { recursive: true });
const result = spawnSync(
    "cargo",
    ["build", "--release", "--lib", "--target", "wasm32-unknown-unknown", "--target-dir", target],
    { cwd: crate, encoding: "utf8" }
);
if (result.status !== 0) {
    // A spawn that never started has no status and no output; the usual cause
    // is cargo not being on PATH.
    if (result.error) process.stderr.write(`cargo could not be run: ${String(result.error)}\n`);
    process.stderr.write(result.stdout ?? "");
    process.stderr.write(result.stderr ?? "");
    process.exit(result.status ?? 1);
}
await copyFile(
    path.join(target, "wasm32-unknown-unknown/release/markdown_core.wasm"),
    path.join(dist, "markdown-core.wasm")
);
const typescript = spawnSync(
    path.join(root, "node_modules/.bin/tsc"),
    ["-p", path.join(packageDirectory, "tsconfig.json")],
    { cwd: root, encoding: "utf8" }
);
if (typescript.status !== 0) {
    process.stderr.write(typescript.stdout);
    process.stderr.write(typescript.stderr);
    process.exit(typescript.status ?? 1);
}
