import { loadBurrow } from "./burrow.js";
import { seedSql } from "./library.js";

function execute(db, sql) {
  const response = db.exec(sql);
  if (!response.ok) throw new Error(response.error);
  return response;
}

export async function createIndexExperiment(wasmBytes) {
  const [scan, index] = await Promise.all([loadBurrow(wasmBytes), loadBurrow(wasmBytes)]);
  const fixture = ["BEGIN", ...seedSql({ loansOnly: true }), "COMMIT"].join(";\n");
  execute(scan, fixture);
  execute(index, fixture);
  execute(index, "CREATE INDEX loans_member ON loans(member);");
  return { scan, index };
}

function validRange(first, last) {
  return [first, last].every(n => Number.isInteger(n) && n >= 1 && n <= 900) && first <= last;
}

// A share link can select two sample IDs only. No SQL or editor state travels.
export function linkedRange(url) {
  const ranges = url.searchParams.getAll("members");
  if (url.hash !== "#index-experiment" || ranges.length !== 1) return null;
  const match = /^([1-9]\d{0,2})-([1-9]\d{0,2})$/.exec(ranges[0]);
  if (!match) return null;
  const [first, last] = match.slice(1).map(Number);
  return validRange(first, last) ? { first, last } : null;
}

export function reportURL(base, { first, last }) {
  if (!validRange(first, last)) throw new Error("Invalid member range");
  return new URL(`?members=${first}-${last}#index-experiment`, base).href;
}

export function compareAccess(experiment, first, last) {
  if (!validRange(first, last)) {
    throw new Error("Enter an increasing member range from 1 to 900.");
  }
  const member = (n) => `'member ${String(n).padStart(4, "0")}'`;
  const predicate = first === last ? `member = ${member(first)}` : `member BETWEEN ${member(first)} AND ${member(last)}`;
  const sql = `SELECT count(*) AS loans, min(day), max(day)\nFROM loans WHERE ${predicate};`;
  const run = (db) => {
    const response = execute(db, sql);
    const result = response.results[0];
    return {
      pages: new Set(response.pages).size,
      examined: result.examined,
      plan: result.plan,
      rows: result.rows,
    };
  };
  const scan = run(experiment.scan);
  const index = run(experiment.index);
  if (JSON.stringify(scan.rows) !== JSON.stringify(index.rows)) {
    throw new Error("The two plans returned different results.");
  }
  return { first, last, sql, scan, index, loans: scan.rows[0][0] };
}

// A fixed set of prefixes keeps the plot reproducible across browsers.
// The crossover is sampled, not a universal threshold for using an index.
export function sweep(experiment, measured) {
  return [1, 5, 10, 25, 50, 100, 250, 500, 900].map(last =>
    measured?.first === 1 && measured.last === last ? measured : compareAccess(experiment, 1, last)
  );
}
