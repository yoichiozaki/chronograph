// Chronograph Playground: a versioned-graph editor running the real engine (WebAssembly).
// Everything here talks to the engine through chronograph.js; see docs/wasm.md for the protocol.
// The parts of the page are modules. Each makes its functions from `page`, which holds what they share.

import { createCanvas } from "./canvas.js";
import { load } from "./chronograph.js";
import { $, h, setStatus } from "./dom.js";
import { createEditing } from "./editing.js";
import { createFiles } from "./files.js";
import { createHistory } from "./history.js";
import { createInspector } from "./inspector.js";
import { createLiveIndex } from "./live_index.js";
import { SAMPLES } from "./samples.js";
import { createSession } from "./session.js";
import { createTools } from "./tools.js";
import { createView } from "./view.js";

const page = {
  engine: null,
  /** The request to open a file that is being read, if any. A later request takes its place, and
   * once the user goes on with the current graph (`changed`) the file no longer replaces that. */
  opening: null,
};
Object.assign(page, createSession(page)); // first: the others take the state from it
for (const create of [createView, createHistory, createEditing, createCanvas, createInspector, createTools, createLiveIndex, createFiles]) {
  Object.assign(page, create(page));
}

/** The tools: one stop of the Tab key, arrow keys, Home and End between them. */
function setupTabs() {
  const tabs = [...$("tools").querySelectorAll("[role=tab]")];
  const show = (tab) => {
    for (const t of tabs) {
      t.setAttribute("aria-selected", String(t === tab));
      t.tabIndex = t === tab ? 0 : -1;
      $(t.getAttribute("aria-controls")).hidden = t !== tab;
    }
  };
  for (const tab of tabs) tab.addEventListener("click", () => show(tab));
  $("tools").addEventListener("keydown", (event) => {
    const i = tabs.indexOf(event.target);
    const to = { ArrowRight: i + 1, ArrowLeft: i - 1, Home: 0, End: tabs.length - 1 }[event.key];
    if (i < 0 || to === undefined) return;
    event.preventDefault();
    const tab = tabs[(to + tabs.length) % tabs.length];
    show(tab);
    tab.focus();
  });
}

function setup(version) {
  const sample = $("sample");
  sample.replaceChildren(...Object.entries(SAMPLES).map(([k, s]) => h("option", { value: k }, s.title)));
  $("load-sample").addEventListener("click", () => page.loadSample(sample.value));
  page.setupFiles();
  page.setupHistory();
  page.setupTools(version);
  page.setupIndex();
  page.setupForms();
  setupTabs();
  page.setupCanvas();
  page.setupPickers();
}

async function main() {
  const engine = $("engine");
  try {
    const t0 = performance.now();
    page.engine = await load(new URL("./chronograph.wasm", import.meta.url));
    const version = page.engine.version();
    engine.textContent = `engine ${version.version} · ${version.algorithms.length} algorithms · loaded in ${(performance.now() - t0).toFixed(0)} ms`;
    engine.classList.add("ready");
    setup(version);
    page.loadSample("rail");
    page.proposeArguments(false);
    window.chronograph = page.engine; // for exploration from the developer console
  } catch (e) {
    engine.textContent = `engine failed to load: ${e.message}`;
    engine.classList.add("failed");
    setStatus(`The WebAssembly engine could not be loaded (${e.message}). The playground needs a browser with WebAssembly and BigInt support.`, true);
  }
}

main();
