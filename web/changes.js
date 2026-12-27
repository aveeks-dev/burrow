// The leaves hold one cell per row. Reading existing tree descriptions avoids
// running COUNT(*) on the user's connection or disturbing the page trace.
function inventory(schema) {
  return new Map(schema.trees.map(tree => {
    const rows = tree.pages.reduce((n, p) => n + (p.leaf ? p.cells : 0), 0);
    return [tree.kind + ":" + tree.name, { ...tree, rows }];
  }));
}

// Compare whole runs, including batches that return an error after a write.
export function changes(before, after) {
  const start = inventory(before);
  const end = inventory(after);
  const notes = [];
  for (const [key, tree] of start) {
    if (!end.has(key)) notes.push(`Removed ${tree.kind} ${tree.name}`);
  }
  for (const [key, tree] of end) {
    const previous = start.get(key);
    const count = tree.pages.length;
    if (!previous) {
      notes.push(`Added ${tree.kind} ${tree.name} (${count} ${count === 1 ? "page" : "pages"})`);
    } else if (tree.kind === "table" && previous.rows !== tree.rows) {
      notes.push(`${tree.name} rows: ${previous.rows.toLocaleString("en-US")} → ${tree.rows.toLocaleString("en-US")}`);
    }
  }
  return notes.join(" · ");
}
