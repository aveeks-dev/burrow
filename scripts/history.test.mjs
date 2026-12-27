import assert from "node:assert/strict";
import test from "node:test";
import { queryHistory } from "../web/history.js";

test("compare identical SQL across index changes and skip errors", () => {
  const history = queryHistory();
  assert.equal(history.record("lookup", 436), "");
  assert.equal(history.record("index", 44), "");
  assert.equal(history.record("lookup", null), "");
  assert.match(history.record("lookup", 40), /^396 fewer pages/);
  assert.match(history.record("lookup", 41), /^1 more page /);
  assert.match(history.record("lookup", 41), /^Same page count/);
});

test("bounded history preserves exact SQL and separates sessions", () => {
  const history = queryHistory(2);
  history.record("old", 0);
  const sql = "  SELECT 1\nFROM books;  ";
  history.record(sql, 1);
  history.record("bad", null);
  const options = history.options();
  assert.equal(options.length, 2);
  assert.match(options[0][1], /Error/);
  assert.equal(options[1][0], sql);
  assert.match(options[1][1], /1 page · SELECT 1 FROM books;/);
  assert.equal(history.record("old", 2), "");
  assert.deepEqual(queryHistory().options(), []);
});
