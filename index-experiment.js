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
  // The worker runs only reads after seeding. Inspect each layout once.
  return { scan, index, layouts: [layout(scan), layout(index)] };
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

// Page numbers belong to one database. Match leaves across copies by their
// loan ID boundaries, since the full library and small fixture allocate
// different physical pages even when the tree splits are identical.
function layout(db) {
  const { trees } = db.schema();
  const table = trees.find(t => t.kind === "table" && t.name === "loans");
  const index = trees.find(t => t.kind === "index" && t.name === "loans_member");
  const leaves = table.pages.filter(p => p.leaf).sort((a,b) => Number(a.first) - Number(b.first));
  const branches = table.pages.filter(p => !p.leaf);
  return { leaves, branches, index: index?.pages ?? [] };
}

function footprint(layout, touched) {
  const read = p => touched.has(p.pgno);
  const leaves = layout.leaves.map(p => ({ first: Number(p.first), last: Number(p.last), read: read(p) }));
  const data = leaves.filter(p => p.read).length;
  const branches = layout.branches.filter(read).length;
  const index = layout.index.filter(read).length;
  if (data + branches + index !== touched.size) throw new Error("Unclassified page in loan query");
  return { leaves, data, branches, index };
}

export function compareAccess(experiment, first, last) {
  if (!validRange(first, last)) {
    throw new Error("Enter an increasing member range from 1 to 900.");
  }
  const member = (n) => `'member ${String(n).padStart(4, "0")}'`;
  const predicate = first === last ? `member = ${member(first)}` : `member BETWEEN ${member(first)} AND ${member(last)}`;
  const sql = `SELECT count(*) AS loans, min(day), max(day)\nFROM loans WHERE ${predicate};`;
  const run = (db, tree) => {
    const response = execute(db, sql);
    const result = response.results[0];
    const touched = new Set(response.pages);
    return {
      pages: touched.size,
      footprint: footprint(tree ?? layout(db), touched),
      examined: result.examined,
      plan: result.plan,
      rows: result.rows,
    };
  };
  const scan = run(experiment.scan, experiment.layouts?.[0]);
  const index = run(experiment.index, experiment.layouts?.[1]);
  const baseline = scan.footprint.leaves;
  if (baseline.length !== index.footprint.leaves.length || index.footprint.leaves.some((leaf,i) =>
    !baseline[i].read || baseline[i].first !== leaf.first || baseline[i].last !== leaf.last)) {
    throw new Error("Loan leaf ranges do not match the scan");
  }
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
