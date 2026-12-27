import assert from "node:assert/strict";
import test from "node:test";
import { readFile } from "node:fs/promises";
import { loadBurrow } from "../web/burrow.js";
import { changes } from "../web/changes.js";
import { seedSql } from "../web/library.js";

test("actual tree counts follow an open transaction, failed SQL and rollback", async () => {
  const db = await loadBurrow(await readFile(new URL("../web/burrow.wasm", import.meta.url)));
  assert.ok(db.exec(["BEGIN", ...seedSql(), "COMMIT"].join(";")).ok);
  const start = db.schema();
  assert.ok(db.exec("BEGIN; CREATE INDEX loans_member ON loans(member); DELETE FROM loans WHERE day < 200;").inTxn);
  const edited = db.schema();
  assert.match(changes(start, edited), /loans rows: 25,000 → 18,274/);
  assert.match(changes(start, edited), /Added index loans_member \(\d+ pages\)/);
  const error = db.exec("SELECT * FROM missing;");
  assert.equal(error.ok, false);
  assert.equal(error.inTxn, true);
  assert.equal(changes(edited, db.schema()), "");
  assert.equal(db.exec("ROLLBACK;").inTxn, false);
  assert.match(changes(edited, db.schema()), /Removed index loans_member.*18,274 → 25,000/);
  assert.equal(changes(start, db.schema()), "");
});
