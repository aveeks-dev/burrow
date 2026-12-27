import { createConsole } from "./console.js";

let session;
self.onmessage = async ({ data }) => {
  try {
    if (data.bytes) {
      session = await createConsole(data.bytes);
      self.postMessage(session.initial);
    } else {
      self.postMessage(await session.execute(data.sql));
    }
  } catch (error) {
    self.postMessage({ error: error.message });
  }
};
