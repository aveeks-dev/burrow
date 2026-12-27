import assert from "node:assert/strict";
import { readFile } from "node:fs/promises";
import test from "node:test";
import { openConsole } from "../web/console.js";

test("without workers, the same engine retains an uncommitted index across requests", async () => {
  const bytes = await readFile(new URL("../web/burrow.wasm", import.meta.url));
  const session = await openConsole(bytes);
  const query = "SELECT count(*), min(day), max(day) FROM loans WHERE member = 'member 0042';";
  const before = await session.execute(query);
  assert.equal(before.result.pages.length, 436);
  const created = await session.execute("BEGIN; CREATE INDEX loans_member ON loans(member);");
  assert.ok(created.result.inTxn);
  assert.ok(created.schema.trees.some(t => t.name === "loans_member"));
  const after = await session.execute(query);
  assert.equal(after.result.pages.length, 40);
  assert.deepEqual(after.result.results[0].rows, before.result.results[0].rows);
  const rollback = await session.execute("ROLLBACK;");
  assert.equal(rollback.result.inTxn, false);
  assert.deepEqual(rollback.schema, before.schema);
  session.close();
});

test("serialize the console and never repeat a failed write", async () => {
  const requests = [];
  let worker;
  const original = globalThis.Worker;
  globalThis.Worker = class {
    constructor() { worker = this; }
    postMessage(data) {
      requests.push(data);
      if (data.bytes) queueMicrotask(() => this.onmessage({ data: { ms: 42 } }));
    }
    terminate() { this.stopped = true; }
  };
  try {
    const session = await openConsole(new Uint8Array());
    assert.equal(session.initial.ms, 42);
    const first = session.execute("COMMIT;");
    await assert.rejects(session.execute("COMMIT;"), /already running/);
    worker.onerror();
    await assert.rejects(first, /worker failed/);
    assert.equal(requests.length, 2);
    assert.equal(requests[1].sql, "COMMIT;");
    session.close();
    assert.ok(worker.stopped);
  } finally {
    if (original) globalThis.Worker = original;
    else delete globalThis.Worker;
  }
});
