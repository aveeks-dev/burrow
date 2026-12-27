import { recoveryPair, patternCount } from "./recovery.js";

// Bound simultaneous database instances to a single pair. The UI can
// terminate the worker without touching the interactive SQL session.
self.onmessage = async ({ data: { bytes, single } }) => {
  const first = single ?? 1;
  const last = single ?? patternCount;
  for (let seed = first; seed <= last; seed++) {
    try {
      self.postMessage({ pair: await recoveryPair(bytes, seed) });
    } catch (error) {
      self.postMessage({ seed, error: error.message });
      return;
    }
  }
};
