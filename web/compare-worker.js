import { createIndexExperiment, compareAccess, sweep } from "./index-experiment.js";

let database;
self.onmessage = async ({ data: { bytes, first, last } }) => {
  try {
    if (bytes) {
      self.postMessage({ progress: "Loading two copies of 25,000 loans and building the index…" });
      database = await createIndexExperiment(bytes);
      self.postMessage({ progress: "Running both query plans…" });
    }
    const report = compareAccess(database, first, last);
    self.postMessage({ report });
    if (bytes) self.postMessage({ samples: sweep(database, report) });
  } catch (error) {
    self.postMessage({ error: error.message });
  }
};
