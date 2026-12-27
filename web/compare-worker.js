import { createIndexExperiment, compareAccess, sweep } from "./index-experiment.js";

let database;
self.onmessage = async ({ data: { bytes, first, last } }) => {
  try {
    if (bytes) database = await createIndexExperiment(bytes);
    const report = compareAccess(database, first, last);
    self.postMessage({ report, samples: bytes ? sweep(database) : undefined });
  } catch (error) {
    self.postMessage({ error: error.message });
  }
};
