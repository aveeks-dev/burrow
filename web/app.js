import { changes } from "./changes.js";
import { resultPages, cellText } from "./results.js";
import { pageMap } from "./page-map.js";
import { recoveryPair, patternCount, linkedCut, cutURL } from "./recovery.js";
import { queryHistory } from "./history.js";
import { openConsole } from "./console.js";
import { linkedRange, reportURL } from "./index-experiment.js";

const $ = (id) => document.getElementById(id);
const fmt = (n) => n.toLocaleString("en-US");
const esc = (s) => String(s).replace(/[&<>"]/g, (c) => ({ "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;" })[c]);

const FAILED_BATCH = `BEGIN;
CREATE TABLE checkout (id INTEGER PRIMARY KEY, title TEXT);
INSERT INTO checkout VALUES (1, 'Northern Lights');
SELECT * FROM checkout;
INSERT INTO checkout VALUES (2, 'Side Streets'), (1, 'Duplicate');
ROLLBACK;`;

const EXAMPLES = [
  ["Look up one book", "SELECT title, year, pages\nFROM books\nWHERE id = 2024;"],
  ["A range of ids", "SELECT id, title, year\nFROM books\nWHERE id BETWEEN 1500 AND 1520;"],
  ["Loans by one member", "SELECT count(*) AS loans, min(day), max(day)\nFROM loans\nWHERE member = 'member 0042';"],
  ["Index that column", "CREATE INDEX loans_member ON loans(member);"],
  [
    "Three-table join",
    "SELECT a.name, count(*) AS loans\nFROM authors a\nJOIN books b ON b.author_id = a.id\nJOIN loans l ON l.book_id = b.id\nWHERE a.country = 'Chile'\nGROUP BY a.name\nORDER BY loans DESC\nLIMIT 5;",
  ],
  ["Browse the catalog", "SELECT id, title, author_id, year, pages\nFROM books ORDER BY id;"],
  ["Trace a failed batch", FAILED_BATCH],
  ["First page, no sort", "SELECT id, title FROM books\nORDER BY id\nLIMIT 8;"],
  [
    "Undo with ROLLBACK",
    "BEGIN;\nDELETE FROM loans WHERE day < 200;\nSELECT count(*) AS during_delete FROM loans;\nROLLBACK;\nSELECT count(*) AS after_rollback FROM loans;",
  ],
];

// ---------------------------------------------------------------------------
// A small library, generated the same way every time.

// ---------------------------------------------------------------------------

let db;
let schema;
let activeTree = "books";
let lastPages = [];

function setStatus(text, isError = false) {
  $("status").textContent = text;
  $("status").classList.toggle("error", isError);
}

function clearOutputs() {
  $("changes").hidden = $("statement-label").hidden = $("row-window").hidden = $("batch").hidden = true;
  $("result-tools").hidden = true;
  $("filter-rows").oninput = $("record-mode").onclick = null;
  $("result").removeAttribute("tabindex");
  $("statement").replaceChildren();
  $("statement").onchange = $("previous-rows").onclick = $("next-rows").onclick = null;
  for (const id of ["result", "plan", "counters", "range"]) $(id).replaceChildren();
}

function browseOutputs(outs) {
  if (!outs.length) return;
  const { selected, labels, page } = resultPages(outs);
  const menu = $("statement");
  const filter = $("filter-rows");
  const toggle = $("record-mode");
  // Keep the view for each statement independent, including when revisiting
  // a SELECT that ran before a rollback. A new execution discards all views.
  const views = outs.map(() => ({ filter: "", record: false, start: 0 }));
  if (outs.length > 1) {
    $("batch").hidden = $("statement-label").hidden = false;
    $("batch").textContent = `Run totals · ${fmt(outs.length)} statements`;
    const options = document.createDocumentFragment();
    labels.forEach((label, i) => options.append(new Option(label, String(i))));
    menu.replaceChildren(options);
    menu.selectedIndex = selected;
    menu.onchange = () => show(menu.selectedIndex);
  }
  function show(index, offset) {
    const view = views[index];
    const { output, rows, summary, plan, previous, next, start, matchesCell } = page(index, offset ?? view.start, view);
    // Preserve the exact record while switching between it and its table page.
    if (offset !== undefined || view.record) view.start = start;
    function field(tag, value) {
      const type = value === null ? "null" : typeof value === "string" ? "" : "num";
      const text = value === "" ? '<span class="null">Empty string</span>' : esc(cellText(value));
      return `<${tag} class="${type}">${matchesCell(value) ? "<mark>" + text + "</mark>" : text}</${tag}>`;
    }
    $("filter-label").hidden = output.rows.length < 2;
    toggle.hidden = output.columns.length < 2 || !output.rows.length;
    $("result-tools").hidden = $("filter-label").hidden && toggle.hidden;
    toggle.setAttribute("aria-pressed", String(view.record));
    if (filter.value !== view.filter) filter.value = view.filter;
    filter.oninput = () => {
      view.filter = filter.value;
      show(index, 0);
    };
    toggle.onclick = () => {
      view.record = !view.record;
      show(index);
    };
    const result = $("result");
    result.scrollTop = result.scrollLeft = 0;
    $("plan").textContent = plan;
    $("row-window").hidden = !summary || (!view.record && !view.filter && outs.length === 1 &&
      output.total <= rows.length && output.total > 0);
    $("range").textContent = summary;
    const prev = $("previous-rows"), more = $("next-rows");
    prev.parentElement.hidden = previous === null && next === null;
    const focused = document.activeElement;
    prev.disabled = previous === null;
    more.disabled = next === null;
    if (focused === more && more.disabled && !prev.disabled) prev.focus({ preventScroll: true });
    if (focused === prev && prev.disabled && !more.disabled) more.focus({ preventScroll: true });
    prev.onclick = () => show(index, previous);
    more.onclick = () => show(index, next);
    result.removeAttribute("tabindex");
    if (output.columns.length && !rows.length) {
      result.innerHTML = '<p class="msg">' + (view.filter.trim() ? "Clear the filter or try another value." : "No rows returned.") + '</p>';
    } else if (output.columns.length && view.record) {
      result.tabIndex = 0;
      result.innerHTML = "<dl>" + output.columns.map((column, i) =>
        `<dt>${esc(column)}</dt>${field("dd", rows[0][i])}`).join("") + "</dl>";
    } else if (output.columns.length) {
      result.tabIndex = 0;
      const head = output.columns.map(c => `<th scope="col">${esc(c)}</th>`).join("");
      const body = rows.map(row =>
        `<tr>${row.map(value => field("td", value)).join("")}</tr>`).join("");
      result.innerHTML = `<table><caption class="sr-only">Statement ${index + 1} result</caption><thead><tr>${head}</tr></thead><tbody>${body}</tbody></table>`;
    } else {
      result.innerHTML = `<p class="msg">${esc(output.message || "Done.")}</p>`;
    }
  }
  show(selected);
}

function renderResult(res, ms) {
  clearOutputs();
  const counters = $("counters");
  if (!res.ok) {
    const completed = res.results ?? [];
    const count = completed.length;
    const failed = count + 1;
    const txn = res.inTxn ? " Transaction open. Roll back to discard pending changes." : "";
    let message = res.error;
    if (res.statementCount) {
      const skipped = res.statementCount - failed;
      message = `Statement ${failed} of ${res.statementCount} failed. ${res.error}`;
      browseOutputs(completed);
      $("batch").hidden = false;
      $("batch").textContent = `${count} completed · 1 failed · ${skipped} skipped`;
      if (count && !res.inTxn) message += " Check earlier changes before retrying.";
    } else if (res.results) {
      message = "Could not parse SQL. No statements ran. " + res.error;
    }
    if (!count) $("result").innerHTML = `<p class="msg">${esc(res.error)}</p>`;
    setStatus(message + txn, true);
    return;
  }
  const outs = res.results;
  browseOutputs(outs);
  if (!outs.length) {
    setStatus("Enter a SQL statement." + (res.inTxn ? " A transaction is still open." : ""));
    return;
  }

  const unique = new Set(res.pages);
  const examined = outs.reduce((n, o) => n + o.examined, 0);
  const returned = outs.some(o => o.columns.length) ? outs.reduce((n, o) => n + o.total, 0) : null;
  const affected = outs.reduce((n, o) => n + o.affected, 0);
  const cells = [
    [fmt(unique.size), unique.size === 1 ? "page read" : "pages read", "lit"],
    [fmt(examined), examined === 1 ? "row examined" : "rows examined"],
  ];
  if (returned !== null) cells.push([fmt(returned), returned === 1 ? "row returned" : "rows returned"]);
  if (affected) cells.push([fmt(affected), affected === 1 ? "row affected" : "rows affected"]);
  if (res.io.frames) cells.push([fmt(res.io.frames), "log frames written"]);
  cells.push([ms < 1 ? "<1" : ms.toFixed(ms < 10 ? 1 : 0), "ms elapsed"]);
  counters.innerHTML = cells
    .map(([n, label, cls]) => `<div class="counter ${cls ?? ""}"><b>${n}</b><span>${label}</span></div>`)
    .join("");
  const note = outs.length > 1 ? " Select a statement to review its output." : "";
  setStatus(`Ran in ${ms.toFixed(1)} ms.${note}`);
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
  for (const el of document.querySelectorAll("#transaction button, #examples button, #run, #history")) {
    el.disabled = !ready;
  }
}

function syncControls() {
  $("mode").textContent = transactionOpen ? "Transaction open" : "Autocommit";
  $("begin").hidden = transactionOpen;
  $("rollback").hidden = $("commit").hidden = !transactionOpen;
  const built = schema.trees.some(t => t.name === "loans_member" && t.kind === "index");
  const index = $("examples").children[3];
  index.disabled = built;
  index.textContent = built ? "Index exists" : EXAMPLES[3][0];
  for (const button of $("examples").children) {
    if (EXAMPLES[button.dataset.i][1].startsWith("BEGIN;")) button.disabled = transactionOpen;
  }
}

const commands = {
  inspect: "Showing pending checkouts. Roll back to undo the earlier statements.",
  begin: "Transaction started. Run SQL, then roll back to undo changes or commit to keep them in this tab.",
  rollback: "Rolled back the transaction. Your editor is unchanged.",
  commit: "Committed the transaction in this tab. Your editor is unchanged.",
};

async function run(command) {
  if ($("run").disabled) return;
  const sql = command === "inspect" ? "SELECT * FROM checkout ORDER BY id;" : command ? command.toUpperCase() + ";" : $("sql").value;
  $("inspect").hidden = true;
  const before = schema;
  const focus = document.activeElement;
  const controls = document.querySelector(".console");
  const answer = document.querySelector(".answer");
  answer.setAttribute("aria-busy", "true");
  setReady(false);
  // Keep keyboard focus and selection in the editor during Ctrl+Enter.
  $("sql").readOnly = true;
  let res, ms;
  const progress = setTimeout(() => setStatus("Running SQL…"), 150);
  try {
    ({ result: res, ms, schema } = await db.execute(sql));
  } catch (e) {
    clearTimeout(progress);
    // A WebAssembly trap leaves the module unusable. Start a fresh one.
    setStatus("The engine stopped. Reloading the sample data…", true);
    clearOutputs();
    try {
      await boot();
      renderGround();
      setReady(true);
      syncControls();
    } catch {
      setStatus("Could not restart the engine. Reload this tab to try again.", true);
      return;
    }
    setStatus(`The engine crashed (${e.message}) and was restarted with fresh sample data.`, true);
    return false;
  } finally {
    clearTimeout(progress);
    $("sql").readOnly = false;
    answer.removeAttribute("aria-busy");
  }
  setReady(true);
  lastPages = res.pages ?? [];
  // Show the tree the query spent the most time in.
  const counts = treeHits();
  const best = [...counts.entries()].sort((a, b) => b[1] - a[1])[0];
  if (best && best[1] > 0) activeTree = best[0];
  if (!schema.trees.some((t) => t.name === activeTree)) activeTree = schema.trees[0]?.name;
  transactionOpen = res.inTxn;
  syncControls();
  renderResult(res, ms);
  if (sql === FAILED_BATCH && !res.ok && res.inTxn && res.results?.length === 4 &&
      res.error === "UNIQUE constraint failed: checkout.id") {
    $("inspect").hidden = false;
    setStatus("Statement 5 of 6 failed. The duplicate ID stopped the batch before ROLLBACK. Did the other row survive? Check pending rows.", true);
  }
  $("changes").textContent = changes(before, schema);
  $("changes").hidden = !$("changes").textContent;
  const comparison = history.record(sql, res.ok ? new Set(lastPages).size : null);
  if (!command && draft === sql) draft = null;
  refreshHistory();
  if (command === "inspect" && res.ok && res.results[0].total === 1 && res.results[0].rows[0]?.[0] === 1) {
    setStatus("Only checkout 1 remains. The duplicate canceled both inserts in statement 5. Roll back to undo the earlier statements.");
  } else if (command && res.ok) {
    setStatus(commands[command]);
  } else if (res.ok && sql === EXAMPLES[3][1]) {
    setStatus("Index built. Run “Loans by one member” again to see the change.");
  } else if (comparison) {
    $("status").append(" " + comparison);
  }
  renderGround();
  if (document.activeElement === document.body && controls.contains(focus)) {
    const target = command ? $("mode") : focus.disabled ? $("run") : focus;
    target.focus({ preventScroll: true });
  }
  return true;
}

function treeHits() {
  const touched = new Set(lastPages);
  const m = new Map();
  for (const t of schema.trees) m.set(t.name, t.pages.filter((p) => touched.has(p.pgno)).length);
  return m;
}

let map;
let selected;

function inspectPage(page, focus = false) {
  if (!page) return;
  const old = $("strata").querySelector('[aria-pressed="true"]');
  if (old) {
    old.tabIndex = -1;
    old.setAttribute("aria-pressed", "false");
  }
  selected = page;
  const target = $("strata").querySelector(`[data-pg="${page.pgno}"]`);
  target.tabIndex = 0;
  target.setAttribute("aria-pressed", "true");
  const kind = page.leaf ? "leaf" : "branch";
  const read = map.read.includes(page);
  $("page-path").textContent = `Page ${map.path(page).join(" → ")} · ${kind} · ${read ? "read" : "unread"}`;
  $("page-info").textContent = map.describe(page);
  $("next-read").disabled = !map.read.length;
  $("next-read").textContent = map.read.length === 1 ? "Show lit page" : "Next lit page →";
  if (focus) target.focus();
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
  map = tree && pageMap(tree, new Set(lastPages));
  $("inspector").hidden = $("page-guide").hidden = !map?.initial;
  if (!map?.initial) {
    $("legend").textContent = "";
    strata.innerHTML = "";
    return;
  }
  const touched = new Set(lastPages);
  const levels = [];
  for (const p of tree.pages) (levels[p.depth] ??= []).push(p);
  const lit = tree.pages.filter((p) => touched.has(p.pgno)).length;
  $("legend").innerHTML = lit
    ? `The last run read <b>${fmt(lit)}</b> of this tree’s ${fmt(tree.pages.length)} pages.`
    : `The last run read none of this tree’s ${fmt(tree.pages.length)} pages.`;

  strata.innerHTML = levels
    .map((pages, depth) => {
      const dense = pages.length > 14;
      const label = depth === 0 ? "root" : depth === levels.length - 1 ? "leaves" : `level ${depth}`;
      const chambers = pages
        .map((p) => {
          const pct = Math.min(100, Math.round((p.used / 4096) * 100));
          const keys = p.cells ? `${p.first} … ${p.last}` : "empty";
          const title = `Page ${p.pgno} · ${p.leaf ? "leaf" : "branch"} · ${map.describe(p)}`;
          return `<button type="button" tabindex="-1" aria-pressed="false" aria-label="${esc(title)}" class="page ${touched.has(p.pgno) ? "lit" : ""}" data-pg="${p.pgno}" title="${esc(title)}"><span class="pg">page ${p.pgno}</span><span class="keys">${esc(keys)}</span><span class="fill"><i style="width:${pct}%"></i></span></button>`;
        })
        .join("");
      return `<div class="stratum ${dense ? "dense" : ""}"><span class="depth">${label}</span>${chambers}</div>`;
    })
    .join("");
  inspectPage(map.initial);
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

const results = [...document.querySelectorAll("#cut-results button")];
let trials = [];

function showCutLink(view) {
  $("cut-url").value = cutURL(location.href, trials[0].seed, view);
  $("cut-url").hidden = true;
  $("cut-share-result").textContent = "";
  $("cut-share").hidden = false;
}

function inspectLoan() {
  const trace = trials[0]?.trace;
  if (!trace?.length) return;
  const slider = $("loan-id");
  const row = trace[slider.valueAsNumber - Number(slider.min)];
  $("loan-number").textContent = "#" + row.id;
  $("loan-fields").textContent = row.member + " · day " + row.day;
  slider.setAttribute("aria-valuetext", "Loan " + row.id + " of the batch from 401 to 800");
  for (const key of ["recovered", "fresh", "stable"]) {
    $("loan-" + key).textContent = row[key].join(" and ") || "Absent";
  }
  $("loan-match").textContent = row.fresh.length === 2
    ? "IDs " + row.fresh.join(" and ") + " record the same loan twice. Reusing ID " + row.id + " kept one copy."
    : "Loan " + row.id + " was missing after restart. Both retries restored one copy, under different IDs.";
}

function inspectRetry(strategy) {
  showCutLink(strategy);
  const { retries } = trials[0];
  const jump = $("jump-retry");
  jump.hidden = false;
  jump.querySelector("strong").textContent = retries.fresh.duplicates
    ? fmt(retries.fresh.duplicates) + " duplicates with new IDs"
    : "Both retries restored the missing loans";
  jump.querySelector("span").textContent = retries.fresh.duplicates
    ? fmt(retries.fresh.count) + " vs " + fmt(retries.stable.count) + " · Compare retries ↓"
    : fmt(retries.stable.count) + " each · Compare retries ↓";
  inspectLoan();
  for (const key of ["fresh", "stable"]) {
    const button = $(key);
    button.setAttribute("aria-pressed", String(key === strategy));
    button.querySelector("strong").textContent = fmt(retries[key].count) + " loans";
  }
  const { duplicates, conflict } = retries[strategy];
  $("retry-detail").textContent = duplicates
    ? "400 duplicate loans. The first batch survived. The retry used different keys, so the database accepted every loan again."
    : conflict
      ? "The primary key blocked the retry. Burrow checked every stored value against the original batch before treating it as a match."
      : "The first batch was absent. Both retries restored all 400 missing loans. Choose Fully written and run both cuts to see when the ID choice matters.";
}

function inspectCut(index, strategy = "fresh") {
  const trial = trials[index];
  results.forEach((button, i) => button.setAttribute("aria-pressed", String(i === index)));
  const { earlier, commitFrames, recovered, outcome, after, before, acked, seed } = trial;
  $("jump-retry").hidden = $("retry").hidden = acked;
  if (acked) showCutLink("after");
  else inspectRetry(strategy);
  const frames = $("frames");
  frames.hidden = false;
  const kept = recovered.discarded;
  const frame = (cls) => `<div class="frame ${cls}"></div>`;
  frames.innerHTML =
    frame("").repeat(earlier) +
    Array.from({length:commitFrames}, (_, i) =>
      frame(outcome === "complete" ? "ok" : outcome === "lost" ? "lost" : i < kept ? "new" : "torn")
    ).join("");
  $("log-caption").textContent = `Seed ${seed} · ${earlier} earlier log frames in gray · ${commitFrames} new frames`;
  const heading = acked ? "All 400 new loans survived." :
    outcome === "complete" ? "Saved before confirmation." :
    outcome === "lost" ? "The write never reached disk." : "Recovery rejected a partial write.";
  const detail = acked
    ? "COMMIT returned after fsync made the log durable. Recovery replayed the committed changes, shown in yellow."
    : outcome === "complete"
      ? "The disk kept the full write, including its commit record. The yellow frames were replayed even though the caller never received confirmation."
      : outcome === "lost"
        ? "The dashed frames vanished before the log was synced. Recovery found only the earlier commit."
        : `Only ${kept} of ${commitFrames} new frames passed validation. ${fmt(recovered.tornBytes)} trailing bytes could not form valid log frames. Without a valid commit record, recovery ignored the entire batch.`;
  $("verdict").innerHTML = `<h3>${heading}</h3><p>${detail}</p>
    <p>${before} loans before · ${after} after restart. All stored rows matched the expected values. Tree and index checks passed.</p>`;
}

function clearTrials() {
  for (const tile of $("pattern-grid").children) tile.setAttribute("aria-pressed", "false");
  trials = [];
  $("cut-share").hidden = true;
  $("cut-url").value = "";
  $("jump-retry").hidden = $("retry").hidden = true;
  for (const button of results) {
    button.disabled = true;
    button.setAttribute("aria-pressed", "false");
    button.querySelector("strong").textContent = "—";
  }
  $("frames").hidden = true;
  $("verdict").textContent = "";
  $("log-caption").textContent = "Run both cuts to compare this disk pattern.";
}

function showPair(pair, view) {
  trials = pair;
  const seed = pair[0].seed;
  $("disk-seed").value = String(seed);
  results.forEach((button, i) => {
    button.disabled = false;
    button.querySelector("strong").textContent = trials[i].after + " loans";
  });
  for (const tile of $("pattern-grid").children) {
    tile.setAttribute("aria-pressed", String(Number(tile.value) === seed));
  }
  inspectCut(view === "after" ? 1 : 0, view);
}

function lockTrials(busy) {
  $("run-cuts").disabled = $("disk-seed").disabled = busy;
  $("check-patterns").disabled = busy && !sweeping;
  for (const tile of $("pattern-grid").children) tile.disabled = busy && !sweeping;
}

let sweeping;
function stopSweep(message) {
  sweeping.terminate();
  sweeping = null;
  $("check-patterns").textContent = "Test 24 patterns";
  $("pattern-summary").textContent = message;
  lockTrials(false);
}

function sweepPatterns() {
  const grid = $("pattern-grid");
  if (sweeping) {
    stopSweep("Stopped after " + grid.childElementCount + " verified pairs.");
    return;
  }
  $("patterns").hidden = false;
  $("pattern-progress").value = 0;
  $("pattern-counts").textContent = "";
  grid.replaceChildren();
  const totals = { lost: 0, torn: 0, complete: 0 };
  let worker;
  try {
    worker = new Worker(new URL("./recovery-worker.js", import.meta.url), { type: "module" });
    worker.postMessage({ bytes: wasmBytes });
  } catch {
    worker?.terminate();
    $("pattern-summary").textContent = "This browser blocked background checks. Run one pair with the disk selector above.";
    return;
  }
  sweeping = worker;
  lockTrials(true);
  $("check-patterns").textContent = "Stop checks";
  $("pattern-summary").textContent = "Running paired power cuts and checking every row and tree…";
  worker.onerror = worker.onmessageerror = () => {
    if (sweeping === worker) stopSweep("Background checks stopped. Try a single disk pattern.");
  };
  worker.onmessage = ({ data }) => {
    if (sweeping !== worker) return;
    if (data.error) {
      stopSweep("Stopped at seed " + data.seed + ". " + data.error);
      return;
    }
    const { pair } = data;
    const { seed, outcome } = pair[0];
    const tile = document.createElement("button");
    tile.type = "button";
    tile.value = seed;
    tile.className = outcome;
    tile.setAttribute("aria-pressed", String(trials[0]?.seed === seed));
    const label = { lost: "Lost", torn: "Partial", complete: "Full" }[outcome];
    tile.textContent = seed + " · " + label;
    tile.setAttribute("aria-label", "Seed " + seed + " · " + label + " write");
    tile.onclick = () => {
      showPair(pair, "fresh");
      results[0].focus({ preventScroll: true });
      $("cut-results").scrollIntoView({ block: "start" });
    };
    grid.append(tile);
    totals[outcome]++;
    $("pattern-progress").value = seed;
    $("pattern-counts").textContent = totals.lost + " lost · " +
      totals.torn + " partial · " + totals.complete + " full";
    if (seed === patternCount) {
      stopSweep("All " + (2 * seed) + " recoveries passed. Every acknowledged commit kept all 800 loans.");
    }
  };
}

// One fixed pair can still run locally if module workers are unavailable.
// An actual failed integrity check must surface without a second attempt.
async function checkPair(seed) {
  let worker;
  let reply;
  try {
    worker = new Worker(new URL("./recovery-worker.js", import.meta.url), { type: "module" });
    reply = await new Promise((resolve, reject) => {
      worker.onmessage = event => resolve(event.data);
      worker.onerror = worker.onmessageerror = reject;
      worker.postMessage({ bytes: wasmBytes, single: seed });
    });
  } catch {
    return recoveryPair(wasmBytes, seed);
  } finally {
    worker?.terminate();
  }
  if (reply.error) throw Error(reply.error);
  return reply.pair;
}

async function compareCuts(view = "fresh") {
  clearTrials();
  lockTrials(true);
  const seed = Number($("disk-seed").value);
  $("log-caption").textContent = "Reopening both databases and checking every row…";
  try {
    showPair(await checkPair(seed), view);
  } catch (error) {
    $("log-caption").textContent = "The comparison could not finish.";
    $("verdict").textContent = error.message;
  } finally {
    lockTrials(false);
  }
}

// ---------------------------------------------------------------------------

let wasmBytes;

/** Start a fresh engine and load the sample library. Returns the load time in ms. */
async function boot() {
  transactionOpen = false;
  db?.close();
  setStatus("Building the library: 300 authors, 4,000 books, 25,000 loans…");
  db = await openConsole(wasmBytes);
  lastPages = [];
  schema = db.initial.schema;
  return db.initial.ms;
}

let comparisonWorker;

function traceLeaves({ scan, index }) {
  const { leaves, data, branches, index: lookup } = index.footprint;
  const saved = scan.footprint.data - data;
  const overhead = lookup + branches - scan.footprint.branches;
  const word = n => n === 1 ? "page" : "pages";
  $("leaf-summary").textContent = `Trace the reads · ${data} of ${leaves.length} table leaves visited`;
  $("leaf-math").textContent = `The index skips ${saved} data ${word(saved)}. It reads ${lookup} index ${word(lookup)} and ${branches} table branches. ` +
    `The scan reads ${scan.footprint.branches} branches. Finding the rows through the index costs ${overhead} extra ${word(overhead)}.`;
  const picker = $("leaf-picker");
  const map = $("leaf-map");
  const squares = leaves.map(leaf => {
    const square = document.createElement("i");
    if (leaf.read) square.className = "read";
    return square;
  });
  map.replaceChildren(...squares);
  picker.max = leaves.length;
  let selected;
  function inspect(i) {
    if (selected !== undefined) squares[selected].classList.remove("selected");
    selected = i;
    squares[i].classList.add("selected");
    const { first, last, read } = leaves[i];
    const detail = `Leaf ${i + 1} · loans ${fmt(first)}–${fmt(last)} · ${read ? "Read by both plans" : "Skipped by the index"}`;
    picker.value = i + 1;
    picker.setAttribute("aria-valuetext", detail);
    $("leaf-detail").textContent = detail;
  }
  picker.oninput = () => inspect(picker.valueAsNumber - 1);
  map.onclick = event => {
    const i = squares.indexOf(event.target);
    if (i >= 0) inspect(i);
  };
  for (const read of [true, false]) {
    const button = $(read ? "leaf-read" : "leaf-skip");
    button.disabled = !leaves.some(leaf => leaf.read === read);
    button.onclick = () => {
      for (let offset = 1; offset <= leaves.length; offset++) {
        const i = (selected + offset) % leaves.length;
        if (leaves[i].read === read) return inspect(i);
      }
    };
  }
  // Keep the same loan range selected when comparing adjacent samples.
  inspect(picker.valueAsNumber - 1);
}

function displayReport(report) {
  traceLeaves(report);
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
  const range = report.first === report.last ? "Member " + report.first : `Members ${report.first}–${report.last}`;
  const [, earliest, latest] = report.scan.rows[0];
  $("compare-status").textContent = range + " · " + verdict;
  $("agreement").textContent = `Both plans found ${fmt(report.loans)} loans from day ${earliest} to day ${latest}.`;
  $("report-url").value = reportURL(location.href, report);
  $("report-url").hidden = true;
  $("share-result").textContent = "";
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
    button.setAttribute("aria-pressed", String(sample.sql === $("compare-query").textContent));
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
    if ($("compare-results").hidden) {
      status.textContent = "Could not compare plans. Try again.";
    } else {
      $("crossing").textContent = "The chart could not load. Compare again to retry.";
    }
    lock(false);
  }
  lock(true);
  $("compare-results").hidden = true;
  status.textContent = "Running both query plans…";
  try {
    const bytes = comparisonWorker ? undefined : wasmBytes;
    if (bytes) {
      $("sweep").replaceChildren();
      $("crossing").textContent = "Measuring nine ranges…";
    }
    comparisonWorker ??= new Worker(new URL("./compare-worker.js", import.meta.url), { type: "module" });
    comparisonWorker.onerror = fail;
    comparisonWorker.onmessage = ({ data }) => {
      if (data.error) return fail();
      if (data.progress) {
        status.textContent = data.progress;
        return;
      }
      // The chart may arrive while another range is in flight. Only a
      // requested report can replace the current result or unlock the form.
      if (data.samples) return drawSweep(data.samples);
      displayReport(data.report);
      lock(false);
    };
    comparisonWorker.postMessage({ first, last, bytes });
  } catch {
    fail();
  }
}
function bindShare(button, field, feedback) {
  button.onclick = async () => {
    const url = field.value;
    try {
      await navigator.clipboard.writeText(url);
      if (field.value === url) feedback.textContent = "Link copied";
    } catch {
      if (field.value !== url) return;
      feedback.textContent = "Select and copy this link";
      field.hidden = false;
      field.select();
    }
  };
}

async function main() {
  bindShare($("share-range"), $("report-url"), $("share-result"));
  bindShare($("share-cut"), $("cut-url"), $("cut-share-result"));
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
  for (const command of Object.keys(commands)) {
    $(command).addEventListener("click", () => run(command));
  }
  $("run").addEventListener("click", () => run());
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
    $("trees").querySelector('[aria-pressed="true"]')?.focus({ preventScroll: true });
  });
  $("strata").addEventListener("click", (event) => {
    const button = event.target.closest("[data-pg]");
    if (button) inspectPage(map.pages.find((p) => p.pgno === Number(button.dataset.pg)));
  });
  $("strata").addEventListener("keydown", (event) => {
    if (event.altKey || event.ctrlKey || event.metaKey || !["ArrowUp", "ArrowDown", "ArrowLeft", "ArrowRight", "Home", "End"].includes(event.key)) return;
    event.preventDefault();
    inspectPage(map.move(selected, event.key), true);
  });
  $("next-read").onclick = () => {
    inspectPage(map.move(selected, "nextRead"));
    const tile = $("strata").querySelector('[aria-pressed="true"]');
    const box = tile.getBoundingClientRect();
    if (box.top < $("inspector").getBoundingClientRect().bottom || box.bottom > innerHeight) {
      tile.scrollIntoView({ block: "center" });
    }
  };
  for (let seed = 4; seed <= patternCount; seed++) {
    $("disk-seed").add(new Option("Seed " + seed, String(seed)));
  }
  $("check-patterns").onclick = sweepPatterns;
  $("run-cuts").onclick = () => compareCuts();
  $("jump-retry").onclick = () => {
    $("retry-title").focus({ preventScroll: true });
    $("retry").scrollIntoView({ block: "start" });
  };
  $("loan-id").oninput = inspectLoan;
  $("fresh").onclick = () => inspectRetry("fresh");
  $("stable").onclick = () => inspectRetry("stable");
  $("disk-seed").onchange = clearTrials;
  results.forEach((button, i) => button.onclick = () => inspectCut(i));
  let resizeTimer;
  addEventListener("resize", () => {
    clearTimeout(resizeTimer);
    resizeTimer = setTimeout(() => {
      const tree = schema?.trees.find((t) => t.name === activeTree);
      if (tree) drawTunnels(tree, new Set(lastPages));
    }, 120);
  });

  wasmBytes = await (await fetch("burrow.wasm")).arrayBuffer();
  $("compare-index").disabled = false;
  const initial = new URL(location.href);
  const range = linkedRange(initial);
  const cut = linkedCut(initial);
  if (cut) {
    $("disk-seed").value = String(cut.seed);
    await compareCuts(cut.view);
  } else {
    lockTrials(false);
  }
  if (range) {
    $("first-member").value = range.first;
    $("last-member").value = range.last;
    $("index-form").requestSubmit();
  }
  const loadMs = await boot();
  setReady(true);
  $("sql").disabled = false;
  const demo = initial.searchParams.get("demo") === "batch" && !range && !cut;
  $("sql").value = demo ? FAILED_BATCH : EXAMPLES[0][1];
  updateSelection();
  if (!(await run()) || demo) return;
  if (range && location.hash === "#index-experiment") $("index-experiment").scrollIntoView({behavior:"instant"});
  if (cut && location.href === initial.href && !$("plug").contains(document.activeElement)) $("plug").scrollIntoView({behavior:"instant"});
  setStatus(`Library built in ${fmt(Math.round(loadMs))} ms. Try an example or edit the SQL.`);
}

main().catch((e) => setStatus(`Could not start: ${e.message}`, true));
