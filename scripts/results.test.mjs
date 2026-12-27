import test from "node:test";
import assert from "node:assert/strict";
import { readFile } from "node:fs/promises";
import { loadBurrow } from "../web/burrow.js";
import { seedSql } from "../web/library.js";
import { resultPages } from "../web/results.js";

const db = await loadBurrow(await readFile(new URL("../web/burrow.wasm", import.meta.url)));
assert(db.exec(["BEGIN", ...seedSql(), "COMMIT"].join(";")).ok);

test("inspect the deleted and restored loan counts from the same execution", () => {
  const run = db.exec("BEGIN; DELETE FROM loans WHERE day < 200; SELECT count(*) FROM loans; ROLLBACK; SELECT count(*) FROM loans;");
  const view = resultPages(run.results);
  assert.equal(view.selected, 4);
  assert.deepEqual(view.page(4).rows, [[25000]]);
  assert.equal(view.page(1).output.affected, 6726);
  assert.deepEqual(view.page(2).rows, [[18274]]);
  assert.match(view.page(3).output.message, /ROLLBACK/);
  assert.equal(run.inTxn, false);
});

test("the engine preview ends at 500 even when more records match", () => {
  const view = resultPages(db.exec("SELECT id FROM loans ORDER BY id;").results);
  let offset = 0;
  const ids = [];
  while (offset !== null) {
    const page = view.page(0, offset);
    assert.equal(page.previous, offset ? offset - 50 : null);
    assert.match(page.summary, /of 25,000 · Preview limited to 500 rows/);
    ids.push(...page.rows.flat());
    offset = page.next;
  }
  assert.deepEqual(ids, Array.from({length:500}, (_, i) => i + 1));
});

test("statement output controls use engine boundaries and keep query plans separate", () => {
  const view = resultPages(db.exec("EXPLAIN SELECT * FROM books; SELECT ';' AS mark FROM books LIMIT 51; SELECT id FROM books WHERE id=0;").results);
  assert.equal(view.labels.length, 3);
  assert.equal(view.page(0).plan, "");
  assert.match(view.page(1).plan, /SCAN books/);
  assert.equal(view.page(1, 50).summary, "Rows 51–51 of 51");
  assert.equal(view.page(2).summary, "No rows returned");
});
