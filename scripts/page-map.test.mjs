import test from "node:test";
import assert from "node:assert/strict";
import { readFile } from "node:fs/promises";
import { pageMap } from "../web/page-map.js";
import { loadBurrow } from "../web/burrow.js";
import { seedSql } from "../web/library.js";

const db = await loadBurrow(await readFile(new URL("../web/burrow.wasm", import.meta.url)));
assert(db.exec(["BEGIN", ...seedSql(), "COMMIT"].join(";")).ok);
function lookup(name, sql) {
  const result = db.exec(sql);
  assert(result.ok);
  return pageMap(db.schema().trees.find(t => t.name === name), new Set(result.pages));
}

test("the first book lookup exposes a real root-to-leaf path and matching key bounds", () => {
  const map = lookup("books", "SELECT * FROM books WHERE id=2024;");
  const leaf = map.initial;
  assert(leaf.leaf);
  assert(+leaf.first <= 2024 && +leaf.last >= 2024);
  const root = map.move(leaf, "ArrowUp");
  assert(root.children.includes(leaf.pgno));
  assert.deepEqual(map.path(leaf), [root.pgno, leaf.pgno]);
  assert.equal(map.move(leaf, "nextRead"), root);
  assert.equal(map.move(root, "nextRead"), leaf);
  assert.match(map.describe(leaf), /rows.*4,096 bytes/);
});

test("every node in a larger tree has a complete path and an invertible sibling order", () => {
  const map = lookup("loans", "SELECT count(*) FROM loans;");
  assert(map.pages.length > 400);
  for (const [i, p] of map.pages.entries()) {
    assert.equal(map.path(p).length, p.depth + 1);
    assert.equal(map.path(p)[0], map.pages[0].pgno);
    if (i) assert.equal(map.move(map.move(p, "ArrowLeft"), "ArrowRight"), p);
    if (!p.leaf) assert.equal(map.move(map.move(p, "ArrowDown"), "ArrowUp"), p);
  }
});

test("untouched indexes have no lit page and describe entries rather than rows", () => {
  const map = lookup("books_author", "SELECT * FROM loans WHERE id=1;");
  assert.equal(map.read.length, 0);
  assert.equal(map.move(map.initial, "nextRead"), undefined);
  assert.match(map.describe(map.move(map.initial, "End")), /entries/);
});
