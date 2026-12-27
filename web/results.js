// Browse only the outputs already returned by one execution. Re-running SQL
// to page through results could repeat writes or change a transaction.
const limit = 50;
const fmt = n => n.toLocaleString("en-US");

export function resultPages(outputs) {
  const lastQuery = outputs.findLastIndex(o => o.columns.length);
  const selected = lastQuery < 0 ? outputs.length - 1 : lastQuery;
  const labels = outputs.map((o, i) => {
    const name = o.columns.length ? o.columns.join(", ") : o.message || "Done";
    return `${i + 1} · ${name.length > 55 ? name.slice(0,54) + "…" : name}`;
  });

  function page(index, offset = 0) {
    const output = outputs[index];
    const { rows, total, columns, plan } = output;
    const last = Math.max(0, Math.floor((rows.length - 1) / limit) * limit);
    const start = Math.max(0, Math.min(offset, last));
    const end = Math.min(rows.length, start + limit);
    let summary = "";
    if (columns.length) {
      summary = total ? `Rows ${fmt(start + 1)}–${fmt(end)} of ${fmt(total)}` : "No rows returned";
      if (total > rows.length) summary += ` · Preview limited to ${fmt(rows.length)} rows`;
    }
    // EXPLAIN returns the plan itself as a table. Avoid printing it twice.
    const explained = columns.length === 1 && columns[0] === "plan" &&
      total === plan.length && rows.every((row, i) => row[0] === plan[i]);
    return {
      output, rows: rows.slice(start, end), summary,
      plan: explained ? "" : plan.join("\n"),
      previous: start ? start - limit : null,
      next: end < rows.length ? end : null,
    };
  }
  return { selected, labels, page };
}
