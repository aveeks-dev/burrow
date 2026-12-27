// The trace is a set, not a timeline. Traverse in display order (root first),
// and derive ancestry from page pointers even when a parent wasn't read.
export function pageMap(tree, touched) {
  const pages = [...tree.pages].sort((a, b) => a.depth - b.depth);
  const parent = new Map();
  for (const p of pages) for (const child of p.children) parent.set(child, p.pgno);
  const read = pages.filter((p) => touched.has(p.pgno));
  const initial = read.find((p) => p.leaf) ?? read[0] ?? pages[0];

  function path(page) {
    const ids = [page.pgno];
    while (parent.has(ids[0])) ids.unshift(parent.get(ids[0]));
    return ids;
  }

  function move(page, key) {
    const i = pages.indexOf(page);
    switch (key) {
      case "Home": return pages[0];
      case "End": return pages.at(-1);
      case "ArrowLeft": return pages[i - 1];
      case "ArrowRight": return pages[i + 1];
      case "ArrowUp": return pages.find((p) => p.pgno === parent.get(page.pgno));
      case "ArrowDown": return pages.find((p) => p.pgno === page.children[0]);
      case "nextRead": return read.length ? read[(read.indexOf(page) + 1) % read.length] : undefined;
    }
  }

  function describe(p) {
    const labels = p.leaf
      ? (tree.kind === "index" ? ["entry", "entries"] : ["row", "rows"])
      : ["separator key", "separator keys"];
    const kind = labels[p.cells === 1 ? 0 : 1];
    const keys = p.cells ? ` · ${p.first} … ${p.last}` : "";
    return `${p.cells} ${kind}${keys} · ${p.used.toLocaleString("en-US")} of 4,096 bytes`;
  }
  return { pages, initial, path, move, describe, read };
}
