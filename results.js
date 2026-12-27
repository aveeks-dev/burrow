// Browse only the outputs already returned by one execution. Re-running SQL
// to page through results could repeat writes or change a transaction.
const limit = 50;
const fmt = n => n.toLocaleString("en-US");

// Large integers cross the WASM boundary as decimal strings in an object.
export function cellText(value) {
  if (value === null) return "NULL";
  return String(typeof value === "object" ? value.int : value);
}

export function resultPages(outputs) {
  const lastQuery = outputs.findLastIndex(o => o.columns.length);
  const selected = lastQuery < 0 ? outputs.length - 1 : lastQuery;
  const labels = outputs.map((o, i) => {
    const name = o.columns.length ? o.columns.join(", ") : o.message || "Done";
    return `${i + 1} · ${name.length > 55 ? name.slice(0,54) + "…" : name}`;
  });

  function page(index, offset = 0, { filter = "", record = false } = {}) {
    const output = outputs[index];
    const { rows, total, columns, plan } = output;
    const query = filter.trim().toLowerCase();
    const matchesCell = value => !!query && cellText(value).toLowerCase().includes(query);
    const matches = query ? rows.filter(row => row.some(matchesCell)) : rows;
    const size = record ? 1 : limit;
    const last = Math.max(0, Math.floor((matches.length - 1) / size) * size);
    const start = Math.max(0, Math.min(Math.floor(offset / size) * size, last));
    const end = Math.min(matches.length, start + size);
    let summary = "";
    if (columns.length) {
      if (!matches.length) {
        summary = query ? "No matches in preview" : "No rows returned";
      } else {
        const range = record ? "Row " + fmt(start + 1) : "Rows " + fmt(start + 1) + "–" + fmt(end);
        summary = range + " of " + fmt(query ? matches.length : total);
        if (query) summary += matches.length === 1 ? " match" : " matches";
      }
      if (total > rows.length) summary += " · Preview limited to " + fmt(rows.length) + " rows";
    }
    // EXPLAIN returns the plan itself as a table. Avoid printing it twice.
    const explained = columns.length === 1 && columns[0] === "plan" &&
      total === plan.length && rows.every((row, i) => row[0] === plan[i]);
    return {
      output, rows: matches.slice(start, end), summary, start, matchesCell,
      plan: explained ? "" : plan.join("\n"),
      previous: start ? start - size : null,
      next: end < matches.length ? end : null,
    };
  }
  return { selected, labels, page };
}
