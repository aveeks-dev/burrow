// Keep SQL in this tab's memory only. Never retain result rows or replay statements.
export function queryHistory(limit = 12) {
  const entries = [];
  return {
    record(sql, pages) {
      const previous = entries.find((entry) => entry.sql === sql && entry.pages !== null);
      entries.unshift({ sql, pages });
      if (entries.length > limit) entries.pop();
      if (!previous || pages === null) return "";
      const delta = pages - previous.pages;
      if (!delta) return "Same page count as the previous run of this SQL.";
      const count = Math.abs(delta);
      return `${count.toLocaleString("en-US")} ${delta < 0 ? "fewer" : "more"} page${count === 1 ? "" : "s"} than the previous run of this SQL.`;
    },
    options() {
      return entries.map(({ sql, pages }, i) => {
        const cost = pages === null ? "Error" : pages + (pages === 1 ? " page" : " pages");
        const preview = sql.trim().replace(/\s+/g, " ");
        return [sql, `−${i + 1} · ${cost} · ${preview.length > 72 ? preview.slice(0, 71) + "…" : preview}`];
      });
    },
  };
}
