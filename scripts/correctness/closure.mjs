// The coverage closure of the fixtures: grow the fixture inputs by single
// edits until no edit reaches a transition the pool has not reached.
//
// The edits of an input are: insert one token at any scalar boundary, or
// delete one scalar. Tokens are up to two members of every class of the
// alphabet (`alphabet.mjs`) and its keywords. The pool starts as the
// fixture inputs and takes, in a fixed order, every edit that reaches a new
// transition; it is closed when a round takes none. Then every transition
// the pool reaches (cover.mjs: a step after a step of Rust, or a coverage
// guard of C, the oracle) is reached by an input that no single edit of a
// pool input improves on.
//
// `node scripts/correctness/closure.mjs [--rounds N] [--seeds N] [--more FILE] [--out FILE] [--resume]`
// writes the pool, each input with the transitions only it reached when taken,
// and, while the closure runs, where it is: `--resume` goes on from there,
// with the same binary (a parser change moves the transitions, so a closure
// of another build starts over). On a closed pool, `--resume --more FILE`
// takes the inputs of FILE that reach something new and closes the pool
// over their edits, and over the edits of all it holds when it is the
// closure of another build.
import { existsSync, mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { availableParallelism } from "node:os";
import { dirname } from "node:path";
import { representatives, words } from "./alphabet.mjs";
import { createHash } from "node:crypto";
import { build, buildC, fixtures, number, startBoth, transitions, writable } from "./cover.mjs";

const flag = (name, fallback) => {
    const at = process.argv.indexOf(name);
    return at < 0 ? fallback : process.argv[at + 1];
};
const rounds = Number(flag("--rounds", "1000"));
const out = flag("--out", "build/closure/pool.json");

// Whole tokens: the members of each class, the keywords, and the names the
// parser reads from tables, one of each kind.
const tokens = [];
for (const members of representatives().values()) {
    for (const c of members) tokens.push(String.fromCodePoint(c));
}
tokens.push(...words, "&amp;", "div", "pre", "CDATA[");

function edits(input) {
    const scalars = [...input];
    const found = [];
    for (let at = 0; at <= scalars.length; at += 1) {
        const before = scalars.slice(0, at).join("");
        const after = scalars.slice(at).join("");
        for (const token of tokens) found.push(before + token + after);
        if (at < scalars.length) found.push(before + scalars.slice(at + 1).join(""));
    }
    return found;
}

const binary = build();
const driver = buildC();
const made = createHash("sha256").update(readFileSync(binary)).update(readFileSync(driver)).digest("hex");
const workers = availableParallelism();
const chunk = 4000;

/// Run `inputs` in chunks over all workers; call `take` with each chunk's
/// results in input order.
async function each(inputs, take) {
    const chunks = [];
    for (let at = 0; at < inputs.length; at += chunk) chunks.push(inputs.slice(at, at + chunk));
    const pending = new Map();
    let next = 0;
    for (let index = 0; index < chunks.length; index += 1) {
        while (next < chunks.length && next < index + workers) {
            pending.set(next, startBoth(binary, driver, chunks[next]));
            next += 1;
        }
        const done = await pending.get(index);
        pending.delete(index);
        take(done);
    }
}

const reached = new Set();
const pool = [];
const known = new Set();
const crashes = [];
function offer({ input, edges, crash }, parent) {
    if (crash !== undefined) {
        if (!crashes.some((found) => found.input === input)) crashes.push({ input, crash });
        console.log(`  crash: ${JSON.stringify(input)}: ${crash.split("\n")[1] ?? crash}`);
        return;
    }
    if (known.has(input) || !writable(input)) return;
    const fresh = [...edges].filter((edge) => !reached.has(edge));
    if (parent !== undefined && fresh.length === 0) return;
    known.add(input);
    for (const edge of fresh) reached.add(edge);
    pool.push({ input, parent, fresh: fresh.map((edge) => transitions[edge]) });
}

function save(closed, place) {
    mkdirSync(dirname(out), { recursive: true });
    writeFileSync(out, JSON.stringify({ closed, transitions: reached.size, place, crashes, pool }, null, 1));
}

let frontier;
let first = 1;
let from = 0;
// More inputs, as a JSON list: those a fuzzer found, say. Shortest first,
// each is taken only when it reaches a transition the pool does not.
const more = async () => {
    if (!flag("--more")) return;
    const found = JSON.parse(readFileSync(flag("--more"), "utf8")).sort((a, b) => a.length - b.length);
    await each(found, (done) => done.forEach((result) => offer(result, null)));
};
const saved = process.argv.includes("--resume") && existsSync(out) ? JSON.parse(readFileSync(out, "utf8")) : null;
if (saved?.closed) {
    // A closed pool goes on from the inputs `--more` adds, run again with
    // this build, as are the inputs it holds: those without a fixture form
    // are left out.
    const held = saved.pool.filter((entry) => writable(entry.input));
    await each(
        held.map((entry) => entry.input),
        (done) =>
            done.forEach((result) => {
                // What it reaches first, in this build, which `--resume`
                // reads back.
                const entry = { ...held[pool.length] };
                entry.fresh = [...result.edges].filter((edge) => !reached.has(edge)).map((edge) => transitions[edge]);
                for (const edge of result.edges) reached.add(edge);
                known.add(entry.input);
                pool.push(entry);
            })
    );
    crashes.push(...saved.crashes);
    const before = pool.length;
    await more();
    // Of another build, every input is edited again; of this one, only
    // those added.
    const from = saved.place?.made === made ? before : 0;
    frontier = pool.slice(from).map((_, at) => from + at);
    console.log(`reopened: ${before} inputs held, ${pool.length - before} added, ${reached.size} transitions`);
} else if (saved) {
    if (!saved.place) throw new Error(`${out} holds no closure to resume`);
    if (saved.place.made !== made) throw new Error(`${out} is the closure of another build: start over`);
    for (const entry of saved.pool) {
        for (const name of entry.fresh) reached.add(number(name));
        known.add(entry.input);
        pool.push(entry);
    }
    crashes.push(...saved.crashes);
    ({ round: first, frontier, from } = saved.place);
    console.log(
        `resumed round ${first} at ${from}/${frontier.length}: ${pool.length} inputs, ${reached.size} transitions`
    );
} else {
    const seeds = fixtures().slice(0, Number(flag("--seeds", "Infinity")));
    await each(seeds, (done) => done.forEach((result) => offer(result, undefined)));
    await more();
    console.log(`seeds: ${pool.length} inputs, ${reached.size} transitions`);
    frontier = pool.map((_, index) => index);
}

let ran = 0;
for (let round = first; round <= rounds && frontier.length; round += 1) {
    // A resumed round's new inputs start after the frontier it had.
    const before = round === first && from > 0 ? Math.max(...frontier) + 1 : pool.length;
    // Run the edits of many inputs at once, then take them in order.
    let inputs = [];
    let parents = [];
    const flush = async () => {
        let at = 0;
        await each(inputs, (done) => done.forEach((result) => offer(result, parents[at++])));
        ran += inputs.length;
        console.log(`  ran ${ran}: ${pool.length} inputs, ${reached.size} transitions`);
        inputs = [];
        parents = [];
    };
    const queued = new Set();
    for (let at = round === first ? from : 0; at < frontier.length; at += 1) {
        const index = frontier[at];
        for (const input of edits(pool[index].input)) {
            if (known.has(input) || queued.has(input)) continue;
            queued.add(input);
            inputs.push(input);
            parents.push(index);
        }
        if (inputs.length >= workers * chunk) {
            await flush();
            queued.clear();
            save(false, { made, round, frontier, from: at + 1 });
        }
    }
    await flush();
    frontier = pool.slice(before).map((_, at) => before + at);
    save(false, { made, round: round + 1, frontier, from: 0 });
    console.log(`round ${round}: took ${frontier.length}, ${pool.length} inputs, ${reached.size} transitions`);
}

save(frontier.length === 0, { made });
console.log(frontier.length === 0 ? "closed" : "not closed: rounds ran out");
