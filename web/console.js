import { loadBurrow } from "./burrow.js";
import { seedSql } from "./library.js";

// One engine owns the entire session, including uncommitted changes. Send
// results and the tree snapshot together so the page sees one consistent run.
export async function createConsole(bytes) {
  const db = await loadBurrow(bytes);
  const start = performance.now();
  const result = db.exec(["BEGIN", ...seedSql(), "COMMIT"].join(";\n"));
  if (!result.ok) throw new Error(result.error);
  return {
    initial: { ms: performance.now() - start, schema: db.schema() },
    async execute(sql) {
      const start = performance.now();
      const result = db.exec(sql);
      return { ms: performance.now() - start, result, schema: db.schema() };
    },
    close() {},
  };
}

export async function openConsole(bytes) {
  let worker;
  try {
    worker = new Worker(new URL("./console-worker.js", import.meta.url), { type: "module" });
    let busy = false;
    const request = async message => {
      if (busy) throw new Error("A query is already running");
      busy = true;
      try {
        return await new Promise((resolve, reject) => {
          worker.onmessage = ({ data }) => data.error ? reject(new Error(data.error)) : resolve(data);
          worker.onmessageerror = worker.onerror = () => reject(new Error("Console worker failed"));
          worker.postMessage(message);
        });
      } finally {
        worker.onmessage = worker.onmessageerror = worker.onerror = null;
        busy = false;
      }
    };
    const initial = await request({ bytes });
    return {
      initial,
      execute: sql => request({ sql }),
      close: () => worker.terminate(),
    };
  } catch {
    worker?.terminate();
    // Module workers can be blocked by a browser policy. Fall back only
    // during initialization, never resubmit a user's SQL after an error.
    return createConsole(bytes);
  }
}
