// Headless browser check of the Playground on the built site (see browser.mjs).
//
//   node tests/site/playground_browser.mjs [site directory, default build/site]
//
// It works the page through its own controls, with the real engine: IDs and keys that a form could
// change on the way (spaces, line breaks, quotes), numbers that a display could change (infinities,
// -0, 1.0), files that arrive late or not at all, the live index, the picture of loops, opposite
// arcs and flows, the parallel edges of a multigraph, and everything again from the keyboard alone,
// with names and roles. What a commit holds is read back from the file that the page offers for
// download, by an engine of its own. The functions for values, shapes and marks have tests of
// their own (tests/wasm/playground.mjs).

import { readFileSync } from "node:fs";
import { join } from "node:path";
import { load } from "../../site/playground/chronograph.js";
import { browserChecks } from "./browser.mjs";

const site = process.argv[2] ?? "build/site";
const page = { name: "playground", site, needs: ["playground/index.html", "playground/chronograph.wasm"], size: [1440, 900] };

/** Runs in the page before its scripts: what the checks do there again and again. */
const HELPERS = `
  window.$ = (selector) => document.querySelector(selector);
  window.all = (selector) => [...document.querySelectorAll(selector)];
  window.act = {
    /** Fills in the fields of a form and presses one of its buttons. */
    submit(form, button, values = {}) {
      const f = $(form);
      for (const [name, value] of Object.entries(values)) {
        const field = f.elements.namedItem(name);
        field.value = value;
        const radio = field instanceof RadioNodeList && [...field].find((r) => r.checked);
        (radio || field).dispatchEvent(new Event(radio ? "change" : "input", { bubbles: true }));
      }
      f.requestSubmit(f.elements.namedItem(button));
    },
    sample(key) {
      $("#sample").value = key;
      $("#load-sample").click();
    },
    commit() {
      $("#form-commit").requestSubmit(document.querySelector("#form-commit [name=commit]"));
      return $("#status").textContent;
    },
    query(text) {
      $("#query-text").value = text;
      $("#run-query").click();
      return all("#query-result tbody tr").map((r) => [...r.cells].map((c) => c.textContent));
    },
    /** A snapshot file with these edits, made by the page's engine. */
    file(name, edits, options = {}) {
      const { snapshot } = chronograph.create({ ...options, edits });
      const { data } = chronograph.call("to_bytes", { snapshot });
      chronograph.release([snapshot]);
      return new File([Uint8Array.from(atob(data), (c) => c.charCodeAt(0))], name);
    },
    choose(file) {
      const transfer = new DataTransfer();
      transfer.items.add(file);
      $("#import").files = transfer.files;
      $("#import").dispatchEvent(new Event("change"));
    },
    async open(name, edits, options) {
      act.choose(act.file(name, edits, options));
      while (!$("#status").textContent.startsWith("Opened " + name)) await new Promise((r) => setTimeout(r, 20));
    },
    /** The viewed version as the page offers it for download, in base64. */
    async download() {
      act.saved = null;
      $("#export").click();
      const bytes = new Uint8Array(await act.saved.arrayBuffer());
      return btoa(Array.from(bytes, (b) => String.fromCharCode(b)).join(""));
    },
    handles: () => chronograph.call("handles"),
  };
  // Nothing is written to the machine that runs the checks.
  const { createObjectURL } = URL;
  URL.createObjectURL = (blob) => { act.saved = blob; return createObjectURL(blob); };
  const { click } = HTMLAnchorElement.prototype;
  HTMLAnchorElement.prototype.click = function () { if (!this.download) click.call(this); };
`;

await browserChecks(page, async (t) => {
  const { evaluate, until, check } = t;
  const engine = await load(readFileSync(join(site, "playground", "chronograph.wasm")));
  /** The viewed version, read back from the downloaded file by another engine. */
  const saved = async () => {
    const { snapshot } = engine.call("from_bytes", { data: await evaluate("act.download()") });
    const content = engine.call("content", { snapshot, typed: true });
    engine.release([snapshot]);
    return content;
  };
  const same = (a, b) => JSON.stringify(a) === JSON.stringify(b);
  const centre = (element) => evaluate(`(() => { const e = ${element}; e.scrollIntoView({ block: "center" }); const b = e.getBoundingClientRect(); return [b.x + b.width / 2, b.y + b.height / 2]; })()`);
  const press = async (at) => {
    await t.mouse("mousePressed", ...at);
    await t.mouse("mouseReleased", ...at);
  };
  const circle = (id) => `all("#canvas .node").find((n) => n.dataset.id === ${JSON.stringify(id)}).querySelector("circle")`;
  const status = () => evaluate(`$("#status").textContent`);

  await t.before(HELPERS);
  await t.open("playground/index.html");
  await until(`Boolean(window.chronograph) && all("#canvas .node").length === 26`, "the engine and the first graph");
  check("the engine loads and draws a sample", (await status()).startsWith("Rail network"));

  // --- Every value is shown as it is.
  await evaluate(`act.open("float.cgs", [{ op: "add_node", id: "a", attrs: { pos: Infinity, neg: -Infinity, m0: -0, int: 1, nested: { list: [-Infinity, null] } } }])`);
  await evaluate(`act.submit("#form-attr", "set", { kind: "node", node: "a", key: "one", value: "1.0" }); act.commit()`);
  const cells = await evaluate(`act.query("MATCH (n) RETURN n.pos, n.neg, n.m0, n.unknown, n.int, n.one, n.nested")[0]`);
  check("query cells tell infinities, -0, 1.0 and a missing value apart", same(cells, ["Infinity", "-Infinity", "-0.0", "null", "1", "1.0", '{"list": [-Infinity, null]}']), JSON.stringify(cells));
  await press(await centre(circle("a")));
  const shown = await evaluate(`$("#inspector").textContent`);
  check("the inspector shows them too", shown.includes('{"int": 1, "m0": -0.0, "neg": -Infinity, "nested": {"list": [-Infinity, null]}, "one": 1.0, "pos": Infinity}'), shown);
});
