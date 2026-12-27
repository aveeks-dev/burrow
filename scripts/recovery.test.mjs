import test from "node:test";
import assert from "node:assert/strict";
import { readFile } from "node:fs/promises";
import { runRecovery, verifyRecovery } from "../web/recovery.js";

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
