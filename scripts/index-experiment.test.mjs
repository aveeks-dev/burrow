import test from "node:test";
import assert from "node:assert/strict";
import { readFile } from "node:fs/promises";
import { compareAccess, createIndexExperiment, sweep } from "../web/index-experiment.js";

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

test("sampled prefixes cross the scan cost without changing the aggregate", () => {
  const samples = sweep(experiment);
  assert.equal(samples.length, 9);
  assert(samples[0].index.pages < samples[0].scan.pages);
  assert(samples.at(-1).index.pages > samples.at(-1).scan.pages);
  for (const [i, row] of samples.entries()) {
    if (i) assert(row.loans > samples[i - 1].loans);
    assert.deepEqual(row.index.rows, row.scan.rows);
    assert.match(row.index.plan.join(" "), /USING INDEX loans_member/);
  }
});

test("share only the evaluated range and reproduce its plans from the link", async () => {
  const { linkedRange, reportURL } = await import("../web/index-experiment.js");
  const base = "https://example.org/burrow/?other=discard#pages";
  for (const [first,last] of [[1,1], [42,42], [51,83], [1,900], [900,900]]) {
    const original = compareAccess(experiment, first, last);
    const link = reportURL(base, original);
    assert.equal(link, `https://example.org/burrow/?members=${first}-${last}#index-experiment`);
    const parsed = linkedRange(new URL(link));
    assert.deepEqual(compareAccess(experiment, parsed.first, parsed.last), original);
  }
});

test("invalid or ambiguous links never start an experiment", async () => {
  const { linkedRange } = await import("../web/index-experiment.js");
  for (const range of ["","1","1-901","7-5","0-4","1.2-5","01-2","1-5&members=2-7","1-2;DROP"]) {
    assert.equal(linkedRange(new URL(`https://example.org/?members=${range}#index-experiment`)), null);
  }
  assert.equal(linkedRange(new URL("https://example.org/?members=1-25#plug")), null);
});

test("the smaller worker fixture reproduces every full-library plot measurement", async () => {
  const { seedSql } = await import("../web/library.js");
  const { loadBurrow } = await import("../web/burrow.js");
  const bytes = await readFile(new URL("../web/burrow.wasm", import.meta.url));
  const db = await loadBurrow(bytes);
  assert.ok(db.exec(["BEGIN", ...seedSql(), "COMMIT"].join(";")).ok);
  const samples = sweep(experiment);
  for (const sample of samples) {
    const { scan } = compareAccess({ scan: db, index: experiment.index }, 1, sample.last);
    assert.deepEqual(scan, sample.scan);
  }
  assert.ok(db.exec("CREATE INDEX loans_member ON loans(member);").ok);
  assert.deepEqual(sweep({ scan: experiment.scan, index: db }), samples);
});

test("the plot reuses only a requested range that matches a sampled prefix", () => {
  const measured = compareAccess(experiment, 1, 25);
  assert.equal(sweep(experiment, measured)[3], measured);
  assert.deepEqual(sweep(experiment, compareAccess(experiment, 2, 25))[3], measured);
});

test("the one-page loss at 50 members comes from index and table navigation costs", () => {
  const report = compareAccess(experiment, 1, 50);
  const { scan, index } = report;
  for (const run of [scan, index]) {
    const { data, branches, index: lookup, leaves } = run.footprint;
    assert.equal(data + branches + lookup, run.pages);
    assert.equal(leaves.filter(leaf => leaf.read).length, data);
    assert.equal(leaves.at(-1).last, 25000);
    let next = 1;
    for (const leaf of leaves) {
      assert.equal(leaf.first, next);
      next = leaf.last + 1;
    }
  }
  assert.equal(scan.footprint.data - index.footprint.data, 18);
  assert.equal(index.footprint.branches - scan.footprint.branches, 2);
  assert.equal(index.footprint.index, 17);
  assert.equal(index.pages - scan.pages, 1);
});

test("every marked leaf corresponds to a physical page in the engine trace", () => {
  const tree = experiment.index.schema().trees.find(t => t.name === "loans");
  const leaves = tree.pages.filter(p => p.leaf);
  for (const [first,last] of [[42,42],[1,49],[223,401],[1,900]]) {
    const { index, sql } = compareAccess(experiment, first, last);
    const trace = new Set(experiment.index.exec(sql).pages);
    assert.deepEqual(index.footprint.leaves.filter(p => p.read).map(p => p.first),
      leaves.filter(p => trace.has(p.pgno)).map(p => Number(p.first)).sort((a,b) => a-b));
  }
});

test("the displayed member range appears once per plan", () => {
  const { scan, index } = compareAccess(experiment, 1, 50);
  for (const plan of [scan.plan, index.plan]) {
    const text = plan.join("\n");
    assert.equal(text.match(/member BETWEEN 'member 0001' AND 'member 0050'/g)?.length, 1, text);
  }
  assert.doesNotMatch(index.plan.join("\n"), /FILTER/);
});
