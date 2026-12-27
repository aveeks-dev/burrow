import test from "node:test";
import assert from "node:assert/strict";
import { readFile } from "node:fs/promises";
import { recoveryPair, patternCount, runRecovery, verifyRecovery, linkedCut, cutURL } from "../web/recovery.js";

const bytes = await readFile(new URL("../web/burrow.wasm", import.meta.url));

test("repeatable disk patterns cover loss, torn writes and early persistence", async () => {
  for (const seed of [1, 2, 3]) {
    const trial = await runRecovery(bytes, 0, seed);
    assert.equal(trial.outcome, ["lost", "torn", "complete"][seed - 1]);
    assert.equal(trial.after, seed === 3 ? 800 : 400);
    assert.deepEqual(await runRecovery(bytes, 0, seed), trial);
  }
});

test("every acknowledged commit survives the same simulated power cuts", async () => {
  for (let seed = 1; seed <= 16; seed++) {
    const trial = await runRecovery(bytes, 1, seed);
    assert.equal(trial.outcome, "complete");
    assert.equal(trial.after, 800);
    assert.equal(trial.acked, true);
  }
});

test("matching counts cannot mask corrupt rows or a broken index", () => {
  const trial = { intact: true, acked: true };
  assert.throws(() => verifyRecovery(trial, Array(800).fill([1, "bad", 4])), /integrity/);
  assert.throws(() => verifyRecovery({ ...trial, intact: false }, []), /integrity/);
});

test("retries reuse the recovered snapshot and distinguish duplicate work from an ID conflict", async () => {
  for (const seed of [1, 2, 3]) {
    const trial = await runRecovery(bytes, 0, seed);
    const survived = seed === 3;
    assert.deepEqual(trial.retries.fresh, {
      count: survived ? 1200 : 800, conflict: false, duplicates: survived ? 400 : 0,
    });
    assert.deepEqual(trial.retries.stable, { count: 800, conflict: survived, duplicates: 0 });
    assert.equal((await runRecovery(bytes, 1, seed)).retries, null);
  }
});

test("recovery links preserve only a fixed disk pattern and result selection", () => {
  const base = "https://example.test/burrow/?sql=example#pages";
  for (let seed = 1; seed <= patternCount; seed++) for (const view of ["fresh", "stable", "after"]) {
    const url = new URL(cutURL(base, seed, view));
    assert.equal(url.search, `?cut=${seed}-${view}`);
    assert.deepEqual(linkedCut(url), { seed, view });
  }
  for (const query of ["0-fresh", "01-stable", "25-after", "999-fresh", "3-run", "1-after&cut=2-fresh", "2-stable%0A"]) {
    assert.equal(linkedCut(new URL(`?cut=${query}#plug`, base)), null);
  }
  assert.equal(linkedCut(new URL("?cut=1-after#pages", base)), null);
  assert.throws(() => cutURL(base, 1, "other"));
});

test("every loan in the retried batch can be traced across three real snapshots", async () => {
  for (const seed of [1, 2, 3]) {
    const { trace, retries } = await runRecovery(bytes, 0, seed);
    assert.equal(trace.length, 400);
    for (const [offset, row] of trace.entries()) {
      const id = 401 + offset;
      assert.equal(row.id, id);
      assert.equal(row.member, "member " + ((id - 1) % 83));
      assert.equal(row.day, ((id - 1) * 17) % 365 + 1);
      assert.deepEqual(row.recovered, seed === 3 ? [id] : []);
      assert.deepEqual(row.fresh, [...row.recovered, id + 400]);
      assert.deepEqual(row.stable, [id]);
    }
    assert.equal(trace.filter(row => row.fresh.length > 1).length, retries.fresh.duplicates);
    assert.deepEqual((await runRecovery(bytes, 1, seed)).trace, []);
  }
});

test("the bounded sweep checks both commits and retry choices for each disk pattern", async () => {
  const counts = { lost: 0, torn: 0, complete: 0 };
  for (let seed = 1; seed <= patternCount; seed++) {
    const [during, after] = await recoveryPair(bytes, seed);
    assert.equal(during.acked, false);
    assert.equal(after.acked, true);
    assert.equal(after.after, 800);
    assert.equal(during.retries.stable.count, 800);
    assert.equal(during.retries.fresh.duplicates, during.outcome === "complete" ? 400 : 0);
    counts[during.outcome]++;
  }
  assert.deepEqual(counts, { lost: 7, torn: 8, complete: 9 });
  for (const bad of [0, -1, 1.5, 25, "1", NaN]) {
    await assert.rejects(recoveryPair(bytes, bad), /Invalid/);
    assert.throws(() => cutURL("https://example.test", bad, "fresh"));
  }
});
