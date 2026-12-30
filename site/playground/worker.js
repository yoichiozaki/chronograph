// The engine in a thread of its own: answers the requests of engine.js one after the other, as JSON text.

import { load } from "./chronograph.js";

let engine;
onmessage = async ({ data: { module, text } }) => {
  if (module) {
    try {
      engine = await load(module);
      postMessage({ ready: true });
    } catch (e) {
      postMessage({ broken: String(e?.message ?? e) });
    }
    return;
  }
  try {
    postMessage({ reply: engine.exchange(text) });
  } catch (e) {
    // Not an answer of the engine: the module has trapped, and what it holds cannot be relied on.
    postMessage({ broken: String(e?.message ?? e) });
  }
};
