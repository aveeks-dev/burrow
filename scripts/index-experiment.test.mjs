import test from "node:test";
import assert from "node:assert/strict";
import { readFile } from "node:fs/promises";
import { compareAccess, createIndexExperiment } from "../web/index-experiment.js";

const experiment = await createIndexExperiment(await readFile(new URL("../web/burrow.wasm", import.meta.url)));

test("selective equality uses the index and returns the same aggregate through both plans", () => {
  const result = compareAccess(experiment, 42, 42);
  assert.equal(result.loans, 32);
  assert.deepEqual(result.scan.rows, result.index.rows);
  assert(result.index.pages < result.scan.pages);
  assert.match(result.index.plan.join("\n"), /USING INDEX loans_member/);
});

test("reading the whole range makes the index touch more pages than a scan", () => {
  const result = compareAccess(experiment, 1, 900);
  assert.equal(result.loans, 25_000);
  assert.deepEqual(result.scan.rows, result.index.rows);
  assert(result.index.pages > result.scan.pages);
});

test("invalid ranges are rejected before interpolating SQL", () => {
  for (const [first, last] of [[0, 1], [1, 901], [4, 3], [4.5, 9], ["4", 9]]) {
    assert.throws(() => compareAccess(experiment, first, last), /member range/);
  }
});
