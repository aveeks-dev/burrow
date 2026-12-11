// Differential testing against SQLite.
//
// Generates random schemas, data and queries, runs every statement on both
// Burrow (the WebAssembly build) and SQLite (node:sqlite), and fails on the
// first difference: different rows, or one side erroring when the other
// doesn't. Queries stay inside the SQL subset Burrow supports.
//
//   node fuzz/differential.mjs [runs] [statements-per-run] [first-seed]

import { readFileSync } from "node:fs";
import { DatabaseSync } from "node:sqlite";
import { loadBurrow } from "../web/burrow.js";

const RUNS = Number(process.argv[2] ?? 300);
const STEPS = Number(process.argv[3] ?? 120);
const FIRST = Number(process.argv[4] ?? 1);

const wasm = readFileSync(new URL("../target/wasm32-unknown-unknown/release/burrow.wasm", import.meta.url));
const burrow = await loadBurrow(wasm);
// The demo page caps result size; the comparison needs everything.
burrow.setLimits(0, 0);

// SplitMix64 on BigInt is slow; a 32-bit xorshift is plenty here.
function rng(seed) {
  let s = (seed * 2654435761) >>> 0 || 1;
  const next = () => {
    s ^= s << 13; s >>>= 0;
    s ^= s >>> 17;
    s ^= s << 5; s >>>= 0;
    return s / 4294967296;
  };
  return {
    int: (lo, hi) => lo + Math.floor(next() * (hi - lo + 1)),
    pick: (xs) => xs[Math.floor(next() * xs.length)],
    chance: (p) => next() < p,
  };
}

const TABLES = {
  t1: [["id", "INTEGER"], ["a", "INTEGER"], ["b", "TEXT"], ["c", "INTEGER"]],
  t2: [["id", "INTEGER"], ["x", "INTEGER"], ["y", "TEXT"]],
  t3: [["id", "INTEGER"], ["p", "INTEGER"], ["q", "TEXT"]],
};
const TEXTS = ["a", "b", "ab", "B", "", "abc", "10", "5", "zz", "a_c", "it''s"];

function literal(r, type) {
  if (r.chance(0.12)) return "NULL";
  if (type === "TEXT" || (type === undefined && r.chance(0.3))) return `'${r.pick(TEXTS)}'`;
  if (r.chance(0.05)) return `'${r.pick(TEXTS)}'`; // text into an INTEGER column
  return String(r.int(-6, 12));
}

function column(r, tables, type) {
  const choices = [];
  for (const [alias, name] of tables)
    for (const [col, ty] of TABLES[name]) if (!type || ty === type) choices.push(`${alias}.${col}`);
  return r.pick(choices);
}

function scalar(r, tables, depth) {
  if (depth <= 0 || r.chance(0.35)) return r.chance(0.65) ? column(r, tables) : literal(r);
  const sub = () => scalar(r, tables, depth - 1);
  switch (r.int(0, 7)) {
    case 0: case 1: return `(${sub()} ${r.pick(["+", "-", "*"])} ${sub()})`;
    case 2: return `(${sub()} ${r.pick(["/", "%"])} ${sub()})`;
    case 3: return `(${sub()} || ${sub()})`;
    case 4: return `coalesce(${sub()}, ${sub()})`;
    case 5: return `length(${sub()})`;
    case 6: return `${r.pick(["upper", "lower"])}(${column(r, tables, "TEXT")})`;
    // abs() of text gives a REAL in SQLite, and Burrow has no REAL type.
    default: return `(-${column(r, tables, "INTEGER")})`;
  }
}

function predicate(r, tables, depth) {
  if (depth > 0 && r.chance(0.35)) {
    const op = r.pick(["AND", "OR"]);
    const p = `(${predicate(r, tables, depth - 1)} ${op} ${predicate(r, tables, depth - 1)})`;
    return r.chance(0.15) ? `NOT ${p}` : p;
  }
  const col = column(r, tables);
  switch (r.int(0, 9)) {
    case 0: return `${col} IS ${r.chance(0.5) ? "NOT " : ""}NULL`;
    case 1: {
      const item = () => (r.chance(0.3) ? column(r, tables) : literal(r));
      const lhs = r.chance(0.15) ? literal(r) : col;
      return `${lhs} ${r.chance(0.2) ? "NOT " : ""}IN (${item()}, ${item()}, ${item()})`;
    }
    case 2: return `${col} ${r.chance(0.2) ? "NOT " : ""}BETWEEN ${literal(r)} AND ${literal(r)}`;
    case 3: return `${column(r, tables, "TEXT")} ${r.chance(0.2) ? "NOT " : ""}LIKE '${r.pick(["a%", "%b", "_", "%", "a_c", "%B%"])}'`;
    case 4: return `${scalar(r, tables, 2)} ${r.pick(["=", "<", ">", "<=", ">=", "!="])} ${scalar(r, tables, 1)}`;
    case 5: return `${col} ${r.pick(["=", "<", ">", "<=", ">=", "!="])} ${column(r, tables)}`;
    case 6: return `${col} ${r.chance(0.2) ? "NOT " : ""}BETWEEN ${r.chance(0.5)?column(r,tables):literal(r)} AND ${r.chance(0.5)?column(r,tables):literal(r)}`;
    case 7: return `${col} ${r.pick(["=", "<", ">", "<=", ">="])} ${scalar(r, tables, 1)}`;
    default: return `${col} ${r.pick(["=", "=", "<", ">", "<=", ">=", "!=", "<>"])} ${literal(r)}`;
  }
}

function fromClause(r) {
  if (r.chance(0.2)) {
    return [[["t1","t1"],["t2","t2"],["t3","t3"]], `t1 JOIN t2 ON t2.x ${r.pick(["=","<",">="])} t1.${r.pick(["a","c","id"])} JOIN t3 ON t3.${r.pick(["p","id","q"])} = t2.${r.pick(["x","id","y"])}`];
  }
  if (r.chance(0.3)) {
    const on = r.chance(0.7) ? `t2.x = t1.${r.pick(["a", "c", "id"])}` : `t2.y = t1.b`;
    return r.chance(0.5)
      ? [[["t1", "t1"], ["t2", "t2"]], `t1 JOIN t2 ON ${on}`]
      : [[["t2", "t2"], ["t1", "t1"]], `t2, t1 WHERE ${on}`];
  }
  const t = r.pick(["t1", "t2", "t3"]);
  return [[[t, t]], t];
}

function select(r) {
  const [tables, from] = fromClause(r);
  const hasWhere = from.includes(" WHERE ");
  const where = r.chance(0.75) ? `${hasWhere ? " AND" : " WHERE"} ${predicate(r, tables, 2)}` : "";
  if (r.chance(0.3)) {
    // Aggregate query.
    const g = r.chance(0.7) ? (r.chance(0.3) ? `(${column(r, tables, "INTEGER")} % 3)` : column(r, tables)) : null;
    const aggs = [];
    for (let i = 0; i < r.int(1, 3); i++) {
      aggs.push(r.pick([
        "count(*)",
        `count(${column(r, tables)})`,
        `sum(${column(r, tables, "INTEGER")})`,
        `min(${column(r, tables)})`,
        `max(${column(r, tables)})`,
        `count(DISTINCT ${column(r, tables)})`,
      ]));
    }
    const items = g ? [g, ...aggs] : aggs;
    // Sometimes compare inside the select list after grouping too.
    if (g && r.chance(0.2)) items.push(`${g} IN (${literal(r)}, ${literal(r)})`);
    const havings = [
      () => `count(*) ${r.pick([">", ">=", "="])} ${r.int(1, 3)}`,
      () => `${g} ${r.chance(0.2) ? "NOT " : ""}IN (${literal(r)}, ${literal(r)})`,
      () => `${g} ${r.pick(["=", "<", ">=", "!="])} ${literal(r)}`,
      () => `${r.pick(aggs)} ${r.pick([">", "<=", "="])} ${literal(r)}`,
    ];
    const having = g && r.chance(0.4) ? ` HAVING ${r.pick(havings)()}` : "";
    const order = ` ORDER BY ${items.map((_, i) => `${i + 1}${r.chance(0.3) ? " DESC" : ""}`).join(", ")}`;
    return `SELECT ${items.join(", ")} FROM ${from}${where}${g ? ` GROUP BY ${g}` : ""}${having}${order}`;
  }
  const items = [];
  for (let i = 0; i < r.int(1, 4); i++) items.push(r.chance(0.7) ? column(r, tables) : scalar(r, tables, 2));
  const distinct = r.chance(0.15) ? "DISTINCT " : "";
  let tail = "";
  if (!distinct && r.chance(0.25)) {
    const keys = tables.map(([a]) => `${a}.id${r.chance(0.3) ? " DESC" : ""}`);
    tail += ` ORDER BY ${keys.join(", ")}`;
    if (r.chance(0.5)) tail += ` LIMIT ${r.int(0, 8)}${r.chance(0.3) ? ` OFFSET ${r.int(0, 4)}` : ""}`;
  } else if (r.chance(0.5)) {
    // Ordering by every output column makes the result fully determined.
    tail += ` ORDER BY ${items.map((_, i) => `${i + 1}${r.chance(0.3) ? " DESC" : ""}`).join(", ")}`;
    if (r.chance(0.5)) tail += ` LIMIT ${r.int(0, 8)}${r.chance(0.3) ? ` OFFSET ${r.int(0, 4)}` : ""}`;
  }
  return `SELECT ${distinct}${items.join(", ")} FROM ${from}${where}${tail}`;
}

function insert(r, t, withId) {
  const cols = TABLES[t];
  const rows = [];
  for (let i = 0; i < r.int(1, 4); i++) {
    const vals = cols.slice(withId ? 0 : 1).map(([c, ty]) => (c === "id" ? String(r.int(1, 60)) : literal(r, ty)));
    rows.push(`(${vals.join(", ")})`);
  }
  const names = cols.slice(withId ? 0 : 1).map(([c]) => c);
  return `INSERT INTO ${t} (${names.join(", ")}) VALUES ${rows.join(", ")}`;
}

function write(r) {
  const t = r.pick(["t1", "t2", "t3"]);
  const cols = TABLES[t];
  const tables = [[t, t]];
  switch (r.int(0, 5)) {
    case 0: case 1: case 2:
      return insert(r, t, r.chance(0.4));
    case 3: case 4: {
      if (r.chance(0.1)) {
        // Changing the primary key of several rows at once can collide halfway
        // through, and whether it does depends on the order rows are visited,
        // which is up to each planner. Change one row at a time instead.
        const v = r.chance(0.5) ? literal(r, "INTEGER") : scalar(r, tables, 1);
        return `UPDATE ${t} SET id = ${v} WHERE id = ${r.int(1, 40)}`;
      }
      const [c, ty] = r.pick(cols.slice(1));
      const v = r.chance(0.5) ? literal(r, ty) : scalar(r, tables, 1);
      return `UPDATE ${t} SET ${c} = ${v}${r.chance(0.8) ? ` WHERE ${predicate(r, tables, 1)}` : ""}`;
    }
    default:
      return `DELETE FROM ${t} WHERE ${predicate(r, tables, 1)}`;
  }
}

function runSqlite(db, sql) {
  try {
    const stmt = db.prepare(sql);
    if (/^\s*select/i.test(sql)) {
      stmt.setReturnArrays?.(true);
      const rows = stmt.all();
      return { ok: true, rows: rows.map((row) => (Array.isArray(row) ? row : Object.values(row))) };
    }
    stmt.run();
    return { ok: true, rows: [] };
  } catch (e) {
    return { ok: false, error: e.message };
  }
}

function runBurrow(sql) {
  const r = burrow.exec(sql);
  if (!r.ok) return { ok: false, error: r.error };
  return { ok: true, rows: r.results.at(-1)?.rows ?? [] };
}

const norm = (v) => (typeof v === "bigint" ? Number(v) : v);
const same = (a, b) => JSON.stringify(a.map((r) => r.map(norm))) === JSON.stringify(b.map((r) => r.map(norm)));
const sortRows = (rows) => [...rows].map((r) => r.map(norm)).sort((x, y) => (JSON.stringify(x) < JSON.stringify(y) ? -1 : 1));

let statements = 0;
let selects = 0;
let errorsAgreed = 0;
const errorKinds = new Map();
for (let seed = FIRST; seed < FIRST + RUNS; seed++) {
  const r = rng(seed);
  burrow.reset();
  const lite = new DatabaseSync(":memory:");
  const setup = [
    "CREATE TABLE t1 (id INTEGER PRIMARY KEY, a INTEGER, b TEXT, c INTEGER)",
    "CREATE TABLE t2 (id INTEGER PRIMARY KEY, x INTEGER, y TEXT)",
    "CREATE TABLE t3 (id INTEGER PRIMARY KEY, p INTEGER, q TEXT)",
  ];
  for (const [ix, t, c] of [["t3_p", "t3", "p"], ["t3_q", "t3", "q"], ["t1_a", "t1", "a"], ["t1_b", "t1", "b"], ["t1_c", "t1", "c"], ["t2_x", "t2", "x"], ["t2_y", "t2", "y"]])
    if (r.chance(0.5)) setup.push(`CREATE INDEX ${ix} ON ${t}(${c})`);
  // Some rows first so selects have something to chew on.
  for (let i = 0; i < 12; i++) setup.push(insert(r, r.pick(["t1", "t2", "t3"]), false));
  let inTxn = false;
  const log = [];
  const steps = [...setup];
  for (let i = 0; i < STEPS; i++) {
    const roll = r.int(0, 99);
    if (roll < 4 && !inTxn) { steps.push("BEGIN"); inTxn = true; }
    else if (roll < 8 && inTxn) { steps.push(r.chance(0.5) ? "COMMIT" : "ROLLBACK"); inTxn = false; }
    else if (roll < 45) steps.push(write(r));
    else steps.push(select(r));
  }
  if (inTxn) steps.push("COMMIT");
  steps.push("SELECT * FROM t1 ORDER BY id", "SELECT * FROM t2 ORDER BY id", "SELECT * FROM t3 ORDER BY id");

  for (const sql of steps) {
    log.push(sql);
    statements++;
    const a = runBurrow(sql);
    const b = runSqlite(lite, sql);
    let mismatch = null;
    if (a.ok !== b.ok) mismatch = `burrow ${a.ok ? "succeeded" : `failed: ${a.error}`}, sqlite ${b.ok ? "succeeded" : `failed: ${b.error}`}`;
    else if (!a.ok) {
      errorsAgreed++;
      const kind = a.error.replace(/:.*/, "");
      errorKinds.set(kind, (errorKinds.get(kind) ?? 0) + 1);
    }
    else if (/^\s*select/i.test(sql)) {
      selects++;
      const ordered = /ORDER BY/i.test(sql);
      const eq = ordered ? same(a.rows, b.rows) : same(sortRows(a.rows), sortRows(b.rows));
      if (!eq) mismatch = `rows differ\n  burrow: ${JSON.stringify(a.rows)}\n  sqlite: ${JSON.stringify(b.rows.map((x) => x.map(norm)))}`;
    }
    if (mismatch) {
      console.error(`MISMATCH (seed ${seed}) on:\n  ${sql}\n${mismatch}\n\nstatements so far:\n${log.join(";\n")};`);
      process.exit(1);
    }
  }
  lite.close();
}
console.log(`${RUNS} runs, ${statements} statements (${selects} queries) matched SQLite; ${errorsAgreed} errors raised by both`);
for (const [k, n] of errorKinds) console.log(`  ${n} x ${k}`);
