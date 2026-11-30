import assert from "node:assert/strict";
import fs from "node:fs";
import test from "node:test";

import { buildModel, outputs } from "../generate-node-kinds.mjs";

const read = (relative) => fs.readFileSync(new URL(`../../../${relative}`, import.meta.url), "utf8");
const contract = () => JSON.parse(read("docs/specs/canonical-ast.json"));

test("every committed output is what the contract generates", () => {
    for (const [relative, text] of outputs(buildModel(contract()))) {
        assert.equal(read(relative), text, `${relative} is stale; run scripts/tools/generate-node-kinds.mjs`);
    }
});

test("ordinals must run from 1 without a gap or a repeat", () => {
    const count = contract().kinds.length;
    for (const ordinal of [0, 2, count + 1]) {
        const broken = contract();
        broken.kinds[0].ordinal = ordinal;
        assert.throws(() => buildModel(broken), new RegExp(`ordinals must run 1\\.\\.${count} once each`));
    }
});
