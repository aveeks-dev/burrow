import { queryHistory } from "./history.js";
import { loadBurrow } from "./burrow.js";
import { rng, seedSql } from "./library.js";
import { createIndexExperiment, compareAccess } from "./index-experiment.js";

const $ = (id) => document.getElementById(id);
const reduceMotion = matchMedia("(prefers-reduced-motion: reduce)").matches;
const fmt = (n) => n.toLocaleString("en-US");
const esc = (s) => String(s).replace(/[&<>"]/g, (c) => ({ "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;" })[c]);

const EXAMPLES = [
  ["Look up one book", "SELECT title, year, pages\nFROM books\nWHERE id = 2024;"],
  ["A range of ids", "SELECT id, title, year\nFROM books\nWHERE id BETWEEN 1500 AND 1520;"],
  ["Loans by one member", "SELECT count(*) AS loans, min(day), max(day)\nFROM loans\nWHERE member = 'member 0042';"],
  ["Index that column", "CREATE INDEX loans_member ON loans(member);"],
  [
    "Three-table join",
    "SELECT a.name, count(*) AS loans\nFROM authors a\nJOIN books b ON b.author_id = a.id\nJOIN loans l ON l.book_id = b.id\nWHERE a.country = 'Chile'\nGROUP BY a.name\nORDER BY loans DESC\nLIMIT 5;",
  ],
  ["First page, no sort", "SELECT id, title FROM books\nORDER BY id\nLIMIT 8;"],
  [
    "Undo with ROLLBACK",
    "BEGIN;\nDELETE FROM loans WHERE day < 200;\nSELECT count(*) AS left_inside_txn FROM loans;\nROLLBACK;",
  ],
];

// ---------------------------------------------------------------------------
// A small library, generated the same way every time.

// ---------------------------------------------------------------------------

let db;
let schema;
let activeTree = "books";
let lastPages = [];
let plugSeed = Date.now() >>> 0;

function setStatus(text, isError = false) {
  $("status").textContent = text;
  $("status").classList.toggle("error", isError);
}

function renderResult(res, ms) {
  const result = $("result");
  const plan = $("plan");
  const counters = $("counters");
  if (!res.ok) {
    result.innerHTML = `<p class="msg">${esc(res.error)}</p>`;
    plan.textContent = "";
    counters.innerHTML = "";
    const txn = res.inTxn ? " The statements before it ran, and their transaction is still open: run COMMIT or ROLLBACK." : "";
    setStatus(res.error + txn, true);
    return;
  }
  const outs = res.results;
  const shown = [...outs].reverse().find((o) => o.columns.length) ?? outs.at(-1);
  const messages = outs.filter((o) => o.message).map((o) => o.message);
  if (shown && shown.columns.length) {
    const rows = shown.rows.slice(0, 200);
    const head = shown.columns.map((c) => `<th>${esc(c)}</th>`).join("");
    const body = rows
      .map((r) => `<tr>${r.map((v) => (v === null ? '<td class="null">NULL</td>' : typeof v === "number" ? `<td class="num">${v}</td>` : `<td>${esc(typeof v === "object" ? v.int : v)}</td>`)).join("")}</tr>`)
      .join("");
    result.innerHTML = `<table><caption class="sr-only">Query result</caption><thead><tr>${head}</tr></thead><tbody>${body}</tbody></table>`;
  } else {
    result.innerHTML = `<p class="msg">${esc(messages.join(" · ") || "Done.")}</p>`;
  }
  const planLines = shown?.plan ?? [];
  plan.textContent = planLines.length && !/^EXPLAIN/i.test($("sql").value.trim()) ? planLines.join("\n") : "";

  const unique = new Set(res.pages);
  const examined = outs.reduce((n, o) => n + o.examined, 0);
  const returned = shown?.columns.length ? (shown.total ?? shown.rows.length) : null;
  const affected = outs.reduce((n, o) => n + o.affected, 0);
  const cells = [
    [fmt(unique.size), unique.size === 1 ? "page read" : "pages read", "lit"],
    [fmt(examined), examined === 1 ? "row examined" : "rows examined"],
  ];
  if (returned !== null) cells.push([fmt(returned), returned === 1 ? "row returned" : "rows returned"]);
  if (affected) cells.push([fmt(affected), "rows changed"]);
  if (res.io.frames) cells.push([fmt(res.io.frames), "log frames written"]);
  cells.push([ms < 1 ? "<1" : ms.toFixed(ms < 10 ? 1 : 0), "ms elapsed"]);
  counters.innerHTML = cells
    .map(([n, label, cls]) => `<div class="counter ${cls ?? ""}"><b>${n}</b><span>${label}</span></div>`)
    .join("");
  const note = messages.length && shown?.columns.length ? ` ${messages.join(" · ")}.` : "";
  const txn = res.inTxn ? " A transaction is still open: run COMMIT or ROLLBACK." : "";
  setStatus(`Ran in ${ms.toFixed(1)} ms.${note}${txn}`);
}

const history = queryHistory();
let draft = null;
let transactionOpen = false;

function pendingStatus(action) {
  setStatus(action + " Run to update results." + (transactionOpen ? " Transaction still open." : ""));
}

function updateSelection() {
  for (const button of $("examples").children) {
    button.setAttribute("aria-pressed", String($("sql").value === EXAMPLES[button.dataset.i][1]));
  }
}

function refreshHistory() {
  const menu = $("history");
  menu.replaceChildren(new Option("Query history", ""));
  if (draft !== null) menu.add(new Option("Restore draft", "draft"));
  history.options().forEach(([, label], i) => menu.add(new Option(label, String(i))));
  menu.value = "";
}

function setReady(ready) {
  for (const el of document.querySelectorAll("#examples button, #run, #sql, #history, .plug")) {
    el.disabled = !ready;
  }
}

async function run() {
  if ($("run").disabled) return;
  const sql = $("sql").value;
  const t = performance.now();
  let res;
  try {
    res = db.exec(sql);
  } catch (e) {
    // A WebAssembly trap leaves the module unusable. Start a fresh one.
    setStatus("The engine crashed on that query. Reloading the sample data…", true);
    setReady(false);
    $("result").replaceChildren();
    $("counters").replaceChildren();
    $("plan").replaceChildren();
    try {
      if (await boot() === null) return;
      renderGround();
      setReady(true);
    } catch {
      setStatus("Could not restart the engine. Reload this tab to try again.", true);
      return;
    }
    setStatus(`The engine crashed (${e.message}) and was restarted with fresh sample data.`, true);
    return;
  }
  const ms = performance.now() - t;
  lastPages = res.pages ?? [];
  schema = db.schema();
  // Show the tree the query spent the most time in.
  const counts = treeHits();
  const best = [...counts.entries()].sort((a, b) => b[1] - a[1])[0];
  if (best && best[1] > 0) activeTree = best[0];
  if (!schema.trees.some((t) => t.name === activeTree)) activeTree = schema.trees[0]?.name;
  transactionOpen = res.inTxn;
  renderResult(res, ms);
  const comparison = history.record(sql, res.ok ? new Set(lastPages).size : null);
  if (draft === sql) draft = null;
  refreshHistory();
  if (res.ok && !res.inTxn && sql === EXAMPLES[3][1]) {
    setStatus("Index built. Run “Loans by one member” again to see the change.");
  } else if (comparison) {
    $("status").append(" " + comparison);
  }
  renderGround();
}

function treeHits() {
  const touched = new Set(lastPages);
  const m = new Map();
  for (const t of schema.trees) m.set(t.name, t.pages.filter((p) => touched.has(p.pgno)).length);
  return m;
}

function renderGround() {
  const hits = treeHits();
  $("trees").innerHTML = schema.trees
    .map(
      (t) =>
        `<button type="button" data-tree="${esc(t.name)}" aria-pressed="${t.name === activeTree}" class="${hits.get(t.name) ? "hit" : ""}">${esc(t.name)}<small>${t.kind === "index" ? "index · " : ""}${fmt(t.pages.length)} ${t.pages.length === 1 ? "page" : "pages"}</small></button>`,
    )
    .join("");
  const tree = schema.trees.find((t) => t.name === activeTree);
  const strata = $("strata");
  if (!tree) {
    strata.innerHTML = "";
    return;
  }
  const touched = new Set(lastPages);
  const levels = [];
  for (const p of tree.pages) (levels[p.depth] ??= []).push(p);
  const lit = tree.pages.filter((p) => touched.has(p.pgno)).length;
  $("legend").innerHTML = lit
    ? `The last statement read <b>${fmt(lit)}</b> of this tree’s ${fmt(tree.pages.length)} pages.`
    : `The last statement read none of this tree’s ${fmt(tree.pages.length)} pages.`;

  strata.innerHTML = levels
    .map((pages, depth) => {
      const dense = pages.length > 14;
      const label = depth === 0 ? "root" : depth === levels.length - 1 ? "leaves" : `level ${depth}`;
      const chambers = pages
        .map((p) => {
          const pct = Math.min(100, Math.round((p.used / 4096) * 100));
          const keys = p.cells ? `${p.first} … ${p.last}` : "empty";
          const title = `page ${p.pgno} · ${p.leaf ? "leaf" : "interior"} · ${p.cells} ${p.leaf ? "rows" : "keys"} · ${pct}% full · ${keys}`;
          return `<div class="page ${touched.has(p.pgno) ? "lit" : ""}" data-pg="${p.pgno}" title="${esc(title)}"><span class="pg">page ${p.pgno}</span><span class="keys">${esc(keys)}</span><span class="fill"><i style="width:${pct}%"></i></span></div>`;
        })
        .join("");
      return `<div class="stratum ${dense ? "dense" : ""}"><span class="depth">${label}</span>${chambers}</div>`;
    })
    .join("");
  drawTunnels(tree, touched);
}

// Dashed lines from each lit interior page to the lit pages below it.
function drawTunnels(tree, touched) {
  const strata = $("strata");
  strata.querySelector(".tunnels")?.remove();
  const box = strata.getBoundingClientRect();
  const pos = (pg) => {
    const el = strata.querySelector(`.page[data-pg="${pg}"]`);
    if (!el) return null;
    const r = el.getBoundingClientRect();
    return { x: r.left - box.left + r.width / 2, top: r.top - box.top, bottom: r.bottom - box.top };
  };
  let paths = "";
  let drawn = 0;
  for (const p of tree.pages) {
    if (p.leaf || !touched.has(p.pgno)) continue;
    const a = pos(p.pgno);
    for (const c of p.children) {
      if (!touched.has(c) || drawn > 400) continue;
      const b = pos(c);
      if (!a || !b) continue;
      const mid = (a.bottom + b.top) / 2;
      paths += `<path d="M${a.x} ${a.bottom} C${a.x} ${mid} ${b.x} ${mid} ${b.x} ${b.top}"/>`;
      drawn++;
    }
  }
  strata.insertAdjacentHTML(
    "afterbegin",
    `<svg class="tunnels" width="${box.width}" height="${box.height}" aria-hidden="true">${paths}</svg>`,
  );
}

// ---------------------------------------------------------------------------
// Pull the plug

function logCaption() {
  const n = db.schema().walFrames;
  $("log-caption").textContent = `The log right now: ${fmt(n)} ${n === 1 ? "frame" : "frames"} since the last checkpoint. Each frame is one 4 KB page plus a 16-byte header with its checksum.`;
}

function drawIdleLog() {
  const n = Math.min(db.schema().walFrames, 96);
  $("frames").innerHTML = Array.from({ length: n }, () => '<div class="frame"></div>').join("");
  logCaption();
}

const sleep = (ms) => new Promise((r) => setTimeout(r, reduceMotion ? 0 : ms));
const countLoans = () => db.exec("SELECT count(*) FROM loans").results[0].rows[0][0];

async function plug(phase) {
  const buttons = document.querySelectorAll(".plug");
  buttons.forEach((b) => (b.disabled = true));
  const frames = $("frames");
  const verdict = $("verdict");
  verdict.innerHTML = "";
  const before = countLoans();
  const earlier = db.schema().walFrames;
  const r = rng(plugSeed++);
  const rows = [];
  for (let i = 0; i < 400; i++) {
    rows.push(`(${1 + Math.floor(r() * 4000)}, 'member ${String(1 + Math.floor(r() * 900)).padStart(4, "0")}', ${1 + Math.floor(r() * 730)})`);
  }
  const res = db.plug(`INSERT INTO loans (book_id, member, day) VALUES ${rows.join(",")}`, phase, plugSeed * 2654435761);
  if (!res.ok) {
    verdict.innerHTML = `<h3>The plug stayed in</h3><p>${esc(res.error)}</p>`;
    buttons.forEach((b) => (b.disabled = false));
    return;
  }
  const after = countLoans();
  const n = res.commitFrames;
  const shownEarlier = Math.min(earlier, 96);
  frames.innerHTML =
    Array.from({ length: shownEarlier }, () => '<div class="frame"></div>').join("") +
    Array.from({ length: n }, () => '<div class="frame new" hidden></div>').join("");
  const fresh = [...frames.querySelectorAll(".frame.new")];
  for (let i = 0; i < fresh.length; i++) {
    fresh[i].hidden = false;
    if (i % 2 === 0) await sleep(16);
  }
  await sleep(250);
  frames.classList.add("dark");
  await sleep(450);
  frames.classList.remove("dark");

  const survived = after - before === 400;
  const kept = res.recovered.discarded;
  fresh.forEach((f, i) => {
    f.classList.remove("new");
    if (survived) f.classList.add("ok");
    else if (res.recovered.tornBytes > 0 || kept > 0) f.classList.add(i < kept ? "new" : "torn");
    else f.classList.add("lost");
  });

  const earlierNote = earlier > shownEarlier ? ` (${fmt(earlier - shownEarlier)} older frames not drawn)` : "";
  let title;
  let body;
  if (phase === 1) {
    title = "All 400 loans survived.";
    body = `COMMIT had already returned, which means the log was fsynced. The main database file never saw these pages, but on restart recovery replayed ${fmt(res.recovered.frames)} committed pages from the log.`;
  } else if (survived) {
    title = "The disk kept the whole log write.";
    body = `Power went out before the fsync finished, but all ${n} frames happened to reach the disk with a valid commit record, so recovery replayed them. That is allowed: COMMIT never returned, so either all 400 loans or none of them is a correct outcome.`;
  } else if (res.recovered.tornBytes > 0 || kept > 0) {
    title = "The log write was torn. The transaction is gone, cleanly.";
    body = `${kept ? `${kept} of ${n} frames reached the disk intact, but frame ${kept + 1} did not, so the checksum chain breaks there and the commit record at the end can't be trusted.` : "The first frame of the transaction was already damaged, so the checksum chain breaks right where the transaction starts."} Recovery ignored everything after the last good commit (${fmt(res.recovered.tornBytes)} bytes), so the database is exactly as it was before BEGIN.`;
  } else {
    title = "The log write never reached the disk.";
    body = "Nothing of the transaction was on disk, so recovery had nothing to replay. The database is exactly as it was before BEGIN.";
  }
  const integrity = res.intact ? "Integrity check after recovery: every tree and index is consistent." : "Integrity check failed.";
  verdict.innerHTML = `<h3>${esc(title)}</h3><p>${esc(body)}</p><p>Loans before: ${fmt(before)}. After restart: ${fmt(after)}. ${integrity}</p>
    <div class="key"><span><i style="background:#59626a"></i>earlier log frames${esc(earlierNote)}</span><span><i style="background:var(--lamp)"></i>replayed</span><span><i style="background:var(--lamp-dim)"></i>intact, not committed</span><span><i style="background:repeating-linear-gradient(135deg,var(--bad) 0 3px,transparent 3px 6px)"></i>torn</span><span><i style="border:1px dashed #7b868d"></i>lost</span></div>`;
  buttons.forEach((b) => (b.disabled = false));
  logCaption();
  lastPages = [];
  schema = db.schema();
  renderGround();
}

// ---------------------------------------------------------------------------

let wasmBytes;

/** Start a fresh engine and load the sample library. Returns the load time in ms. */
async function boot() {
  transactionOpen = false;
  db = await loadBurrow(wasmBytes);
  setStatus("Building the library: 300 authors, 4,000 books, 25,000 loans…");
  await new Promise((r) => setTimeout(r, 0));
  const t = performance.now();
  const res = db.exec(["BEGIN", ...seedSql(), "COMMIT"].join(";\n"));
  if (!res.ok) {
    setStatus(`Could not build the sample data: ${res.error}`, true);
    return null;
  }
  lastPages = [];
  schema = db.schema();
  return performance.now() - t;
}

let comparisonWorker;

function displayReport(report) {
  const maxPages = Math.max(report.scan.pages, report.index.pages, 1);
  for (const [key, run] of Object.entries({ scan: report.scan, "index-plan": report.index })) {
    const summary = $("compare-" + key);
    summary.querySelector("meter").value = run.pages / maxPages;
    summary.querySelector(".compare-count").textContent = fmt(run.pages) + " pages read · " + fmt(run.examined) + " rows examined";
    summary.querySelector("pre").textContent = run.plan.join("\n");
  }
  $("compare-query").textContent = report.sql;
  $("compare-results").hidden = false;
  const delta = report.index.pages - report.scan.pages;
  const verdict = delta === 0 ? "Both plans touch the same number of pages." :
    "The index touches " + fmt(Math.abs(delta)) + (delta > 0 ? " more" : " fewer") + (Math.abs(delta) === 1 ? " page." : " pages.");
  $("compare-status").textContent = verdict + " Both plans agree on the count and date range of " + fmt(report.loans) + " loans.";
  for (const b of $("sweep").querySelectorAll("button")) {
    b.setAttribute("aria-pressed", String(b.dataset.sql === report.sql));
  }
}

function drawSweep(samples) {
  const max = Math.max(...samples.flatMap(s => [s.scan.pages, s.index.pages]));
  const firstLoss = samples.find(s => s.index.pages > s.scan.pages);
  $("crossing").textContent = firstLoss ?
    "The first sample where the index reads more pages includes " + firstLoss.last +
    " members. The engine reads the index, then visits the table to fetch loan dates." :
    "Every sampled index lookup touches at most as many pages as a scan.";
  $("sweep").replaceChildren(...samples.map(sample => {
    const button = document.createElement("button");
    button.type = "button";
    button.dataset.sql = sample.sql;
    const label = "Members 1–" + sample.last + ". Index " + sample.index.pages + " pages, scan " + sample.scan.pages + " pages.";
    button.setAttribute("aria-label", label);
    button.title = label;
    const track = document.createElement("span");
    const bar = document.createElement("i");
    bar.style.height = 100 * sample.index.pages / max + "%";
    track.style.setProperty("--scan", 100 * sample.scan.pages / max + "%");
    track.append(bar);
    button.append(track, String(sample.last));
    button.onclick = () => {
      $("first-member").value = sample.first;
      $("last-member").value = sample.last;
      $("first-member").setCustomValidity("");
      displayReport(sample);
    };
    return button;
  }));
}

function runIndexExperiment(event) {
  event.preventDefault();
  const first = $("first-member").valueAsNumber;
  const last = $("last-member").valueAsNumber;
  if (first > last) {
    $("first-member").setCustomValidity("Choose a first member at or below the last member.");
    $("first-member").reportValidity();
    return;
  }
  const status = $("compare-status");
  const lock = busy => {
    for (const input of $("index-form").elements) input.disabled = busy;
    $("sweep").inert = busy;
  };
  function fail() {
    comparisonWorker?.terminate();
    comparisonWorker = undefined;
    status.textContent = "Could not compare plans. Try again.";
    lock(false);
  }
  lock(true);
  status.textContent = "Running both query plans…";
  try {
    const bytes = comparisonWorker ? undefined : wasmBytes;
    comparisonWorker ??= new Worker(new URL("./compare-worker.js", import.meta.url), { type: "module" });
    comparisonWorker.onerror = fail;
    comparisonWorker.onmessage = ({ data }) => {
      if (data.error) return fail();
      if (data.samples) drawSweep(data.samples);
      displayReport(data.report);
      lock(false);
    };
    comparisonWorker.postMessage({ first, last, bytes });
  } catch {
    fail();
  }
}
async function main() {
  $("index-form").oninput = () => $("first-member").setCustomValidity("");
  $("index-form").addEventListener("submit", runIndexExperiment);
  const examples = $("examples");
  examples.innerHTML = EXAMPLES.map(([label], i) => `<button type="button" disabled data-i="${i}" aria-pressed="false">${esc(label)}</button>`).join("");
  examples.addEventListener("click", (e) => {
    const b = e.target.closest("button");
    if (!b) return;
    $("sql").value = EXAMPLES[b.dataset.i][1];
    updateSelection();
    run();
  });
  $("sql").addEventListener("input", () => {
    const firstEdit = draft === null;
    draft = $("sql").value;
    updateSelection();
    if (firstEdit) refreshHistory();
    pendingStatus("Edited.");
  });
  $("history").addEventListener("change", (event) => {
    const key = event.target.value;
    if (!key) return;
    $("sql").value = key === "draft" ? draft : history.options()[Number(key)][0];
    event.target.value = "";
    updateSelection();
    pendingStatus("Loaded into the editor.");
    $("sql").focus();
  });
  $("run").addEventListener("click", run);
  $("sql").addEventListener("keydown", (e) => {
    if (e.key === "Enter" && (e.ctrlKey || e.metaKey)) {
      e.preventDefault();
      run();
    }
  });
  $("trees").addEventListener("click", (e) => {
    const b = e.target.closest("button");
    if (!b) return;
    activeTree = b.dataset.tree;
    renderGround();
  });
  document.querySelectorAll(".plug").forEach((b) => b.addEventListener("click", () => plug(Number(b.dataset.phase))));
  let resizeTimer;
  addEventListener("resize", () => {
    clearTimeout(resizeTimer);
    resizeTimer = setTimeout(() => schema && renderGround(), 120);
  });

  wasmBytes = await (await fetch("burrow.wasm")).arrayBuffer();
  $("compare-index").disabled = false;
  const loadMs = await boot();
  if (loadMs === null) return;
  setReady(true);
  $("sql").value = EXAMPLES[0][1];
  updateSelection();
  run();
  drawIdleLog();
  setStatus(`Ready in ${fmt(Math.round(loadMs))} ms. Try an example or edit the SQL.`);
}

main().catch((e) => setStatus(`Could not start: ${e.message}`, true));
