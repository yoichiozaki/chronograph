// Headless browser check of the Ontology Studio on the built site, with no dependencies: a local
// HTTP server for the site, a Chromium-family browser (Chrome, Edge or Chromium) started headless,
// driven through the Chrome DevTools Protocol over Node's WebSocket client.
//
//   node tests/site/ontology_studio_browser.mjs [site directory, default build/site]
//
// It loads the page, waits for the engine's pipeline, then works through every view with the
// keyboard and the page's own buttons: the repair, the curators' scenario with its merge conflict
// and the semantic conflict, SPARQL, the export and the history. It fails on an exception, a
// console error, a failed request or any request that leaves the local server (the site must work
// offline), and audits accessible names. The browser is found through CHROME_PATH or the usual
// install locations; without one the check is skipped (exit 0), unless CHRONOGRAPH_REQUIRE_BROWSER=1.
// No scripts/verify.py profile runs it; the Pages workflow does, before deploying (see docs/verification.md).

import { spawn } from "node:child_process";
import { existsSync, mkdtempSync, readFileSync, rmSync, statSync } from "node:fs";
import { createServer } from "node:http";
import { tmpdir } from "node:os";
import { extname, join, normalize, resolve, sep } from "node:path";
import { setTimeout as sleep } from "node:timers/promises";

const site = resolve(process.argv[2] ?? "build/site");
const TYPES = {
  ".html": "text/html; charset=utf-8",
  ".js": "text/javascript; charset=utf-8",
  ".mjs": "text/javascript; charset=utf-8",
  ".css": "text/css; charset=utf-8",
  ".json": "application/json; charset=utf-8",
  ".wasm": "application/wasm",
  ".ttl": "text/turtle; charset=utf-8",
  ".txt": "text/plain; charset=utf-8",
  ".svg": "image/svg+xml",
};

function browserPath() {
  const candidates = [
    process.env.CHROME_PATH,
    "C:/Program Files/Google/Chrome/Application/chrome.exe",
    "C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe",
    "C:/Program Files/Microsoft/Edge/Application/msedge.exe",
    "/usr/bin/google-chrome",
    "/usr/bin/chromium",
    "/usr/bin/chromium-browser",
    "/usr/bin/microsoft-edge",
    "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
  ];
  return candidates.find((p) => p && existsSync(p));
}

function serve(root) {
  const requests = [];
  const server = createServer((req, res) => {
    const url = new URL(req.url, "http://localhost");
    let path = normalize(join(root, decodeURIComponent(url.pathname)));
    requests.push(url.pathname);
    if (!path.startsWith(root + sep) && path !== root) {
      res.writeHead(403).end();
      return;
    }
    if (existsSync(path) && statSync(path).isDirectory()) path = join(path, "index.html");
    if (!existsSync(path)) {
      res.writeHead(url.pathname === "/favicon.ico" ? 204 : 404).end();
      return;
    }
    res.writeHead(200, { "content-type": TYPES[extname(path)] ?? "application/octet-stream", "cache-control": "no-store" });
    res.end(readFileSync(path));
  });
  return new Promise((ok) => server.listen(0, "127.0.0.1", () => ok({ server, requests, port: server.address().port })));
}

class Cdp {
  constructor(url) {
    this.ws = new WebSocket(url);
    this.next = 1;
    this.pending = new Map();
    this.handlers = new Map();
    this.ws.addEventListener("message", (event) => {
      const msg = JSON.parse(event.data);
      if (msg.id && this.pending.has(msg.id)) {
        const { ok, fail } = this.pending.get(msg.id);
        this.pending.delete(msg.id);
        if (msg.error) fail(new Error(`${msg.error.message} (${msg.error.code})`));
        else ok(msg.result);
      } else if (msg.method) {
        for (const fn of this.handlers.get(msg.method) ?? []) fn(msg.params);
      }
    });
  }

  open() {
    return new Promise((ok, fail) => {
      this.ws.addEventListener("open", ok, { once: true });
      this.ws.addEventListener("error", fail, { once: true });
    });
  }

  send(method, params = {}) {
    const id = this.next++;
    this.ws.send(JSON.stringify({ id, method, params }));
    return new Promise((ok, fail) => this.pending.set(id, { ok, fail }));
  }

  on(method, fn) {
    this.handlers.set(method, [...(this.handlers.get(method) ?? []), fn]);
  }
}

async function pageTarget(port) {
  for (let i = 0; i < 100; i++) {
    try {
      const list = await (await fetch(`http://127.0.0.1:${port}/json/list`)).json();
      const page = list.find((t) => t.type === "page");
      if (page) return page.webSocketDebuggerUrl;
    } catch {
      // the browser is still starting
    }
    await sleep(100);
  }
  throw new Error("the browser exposed no page target");
}

async function devtoolsPort(profile) {
  const file = join(profile, "DevToolsActivePort");
  for (let i = 0; i < 200; i++) {
    if (existsSync(file)) {
      const [port] = readFileSync(file, "utf8").split("\n");
      if (port) return Number(port);
    }
    await sleep(100);
  }
  throw new Error("the browser did not open its DevTools port");
}

const browser = browserPath();
if (!browser) {
  const message = "SKIP: no Chromium-family browser found (set CHROME_PATH)";
  if (process.env.CHRONOGRAPH_REQUIRE_BROWSER === "1") {
    console.error(message);
    process.exit(1);
  }
  console.log(message);
  process.exit(0);
}
if (!existsSync(join(site, "demo", "ontology", "index.html")) || !existsSync(join(site, "playground", "chronograph.wasm"))) {
  console.error(`error: ${site} is not a built site (run scripts/build_site.py first)`);
  process.exit(1);
}

const { server, requests, port } = await serve(site);
const profile = mkdtempSync(join(tmpdir(), "chronograph studio browser "));
const proc = spawn(
  browser,
  [
    "--headless=new",
    "--remote-debugging-port=0",
    `--user-data-dir=${profile}`,
    "--no-first-run",
    "--no-default-browser-check",
    "--disable-extensions",
    "--disable-background-networking",
    "--disable-component-update",
    "--window-size=1366,900",
    "about:blank",
  ],
  { stdio: "ignore" },
);
const problems = [];
let checks = 0;
const check = (label, ok, detail = "") => {
  checks += 1;
  if (ok) console.log(`ok - studio in ${browser.split(/[\\/]/).at(-1)}: ${label}`);
  else {
    problems.push(`${label}${detail ? `: ${detail}` : ""}`);
    console.log(`not ok - ${label}${detail ? `: ${detail}` : ""}`);
  }
};

try {
  const cdp = new Cdp(await pageTarget(await devtoolsPort(profile)));
  await cdp.open();
  const offsite = [];
  const failed = [];
  const errors = [];
  cdp.on("Network.requestWillBeSent", ({ request }) => {
    const url = new URL(request.url);
    if (!["127.0.0.1", "localhost"].includes(url.hostname) && !["data:", "blob:"].includes(url.protocol)) offsite.push(request.url);
  });
  cdp.on("Network.loadingFailed", (p) => failed.push(`${p.errorText} ${p.requestId}`));
  cdp.on("Network.responseReceived", ({ response }) => {
    if (response.status >= 400) failed.push(`${response.status} ${response.url}`);
  });
  cdp.on("Runtime.exceptionThrown", ({ exceptionDetails }) => errors.push(exceptionDetails.exception?.description ?? exceptionDetails.text));
  cdp.on("Runtime.consoleAPICalled", ({ type, args }) => {
    if (type === "error") errors.push(args.map((a) => a.value ?? a.description).join(" "));
  });
  cdp.on("Log.entryAdded", ({ entry }) => {
    if (entry.level === "error" && !entry.url?.endsWith("/favicon.ico")) errors.push(entry.text);
  });
  await Promise.all([cdp.send("Network.enable"), cdp.send("Runtime.enable"), cdp.send("Log.enable"), cdp.send("Page.enable")]);
  const evaluate = async (expression) => {
    const out = await cdp.send("Runtime.evaluate", { expression, awaitPromise: true, returnByValue: true });
    if (out.exceptionDetails) throw new Error(`${expression}: ${out.exceptionDetails.exception?.description ?? out.exceptionDetails.text}`);
    return out.result.value;
  };
  const until = async (expression, label, timeout = 60000) => {
    const t0 = Date.now();
    while (Date.now() - t0 < timeout) {
      if (await evaluate(expression)) return true;
      await sleep(100);
    }
    throw new Error(`timed out waiting for ${label}`);
  };
  const key = async (k) => {
    const code = { ArrowRight: 39, ArrowLeft: 37, Home: 36, End: 35, Tab: 9, Enter: 13 }[k];
    for (const type of ["keyDown", "keyUp"]) await cdp.send("Input.dispatchKeyEvent", { type, key: k, code: k, windowsVirtualKeyCode: code });
  };
  const click = async (id) => {
    await evaluate(`document.getElementById(${JSON.stringify(id)}).click()`);
    await until(`document.getElementById("studio").getAttribute("aria-busy") === "false"`, `the action of #${id}`);
  };
  const status = () => evaluate(`document.getElementById("status").textContent`);
  const alert = () => evaluate(`document.getElementById("alert").hidden ? "" : document.getElementById("alert").textContent`);

  const t0 = Date.now();
  await cdp.send("Page.navigate", { url: `http://127.0.0.1:${port}/demo/ontology/index.html` });
  await until(`document.getElementById("studio")?.getAttribute("aria-busy") === "false" && document.getElementById("status").textContent.length > 0`, "the pipeline");
  const ready = Date.now() - t0;
  check("the engine loads and the pipeline runs", (await status()).startsWith("Ready"), `${await status()} ${await alert()}`);
  const timings = await evaluate(`JSON.stringify(window.studio.timings)`);
  console.log(`# page ready in ${ready} ms; engine timings: ${timings}`);
  check("the key figures are the engine's", (await evaluate(`[...document.querySelectorAll("#kpis dd")].filter((d) => /\\d/.test(d.textContent)).length`)) === 6);

  // Keyboard: the tabs move with the arrow keys, Home and End, and each panel renders.
  await evaluate(`document.getElementById("tab-sources").focus()`);
  const views = await evaluate(`[...document.querySelectorAll("#views [role=tab]")].map((t) => t.dataset.view)`);
  for (let i = 1; i <= views.length; i++) {
    await key("ArrowRight");
    const view = views[i % views.length];
    const state = await evaluate(`({
      selected: document.querySelector("#views [aria-selected=true]").dataset.view,
      focused: document.activeElement.dataset.view,
      visible: !document.getElementById(${JSON.stringify(view)}).hidden,
      heading: document.querySelector("#${view} h2")?.textContent ?? "",
      roving: [...document.querySelectorAll("#views [role=tab]")].filter((t) => t.tabIndex === 0).length,
    })`);
    check(`ArrowRight reaches ${view}`, state.selected === view && state.focused === view && state.visible && state.heading.length > 0 && state.roving === 1, JSON.stringify(state));
  }
  await key("End");
  check("End selects the last view", (await evaluate(`document.activeElement.dataset.view`)) === views.at(-1));
  await key("Home");
  check("Home selects the first view", (await evaluate(`document.activeElement.dataset.view`)) === views[0]);

  // The workflow through the page's own controls.
  await evaluate(`location.hash = "#repair"`);
  await until(`!document.getElementById("repair").hidden`, "the repair view");
  await click("compute-repair");
  check("the repair is computed", (await status()).startsWith("Repair computed"), await status());
  await click("apply-repair");
  check("applying the repair commits, and the reasoner follows incrementally", /reasoner incremental/.test(await status()), await status());
  await evaluate(`location.hash = "#curators"`);
  await until(`!document.getElementById("curators").hidden`, "the curators view");
  for (const who of ["alice", "bob"]) {
    await click(`step-${who}-0`);
    await click(`steps-${who}`);
  }
  check("both curators' scenarios commit", (await evaluate(`document.querySelectorAll("#curators .steps li.done").length`)) > 0 && !(await alert()), await alert());
  await evaluate(`document.getElementById("merge-from").value = "alice"; document.getElementById("merge-into").value = "main"`);
  await click("merge");
  check("alice merges into main", /Merge alice into main/.test(await status()), await status());
  await evaluate(`document.getElementById("merge-from").value = "bob"; document.getElementById("merge-into").value = "main"`);
  await click("merge");
  check("bob's merge reports a conflict", /conflict/.test(await status()) && (await evaluate(`document.querySelectorAll("#curators tbody input[type=radio]").length`)) >= 2, await status());
  await click("resolve");
  check("resolving merges", /Merge bob into main/.test(await status()), await status());
  check("the reasoner shows the semantic conflict of the merge", (await evaluate(`document.querySelector("#curators").textContent.includes("unsatisfiable")`)) === true);
  const undo = await evaluate(`[...document.getElementById("undo-version").options].find((o) => o.textContent.includes("Every pneumonia"))?.value ?? ""`);
  await evaluate(`document.getElementById("undo-version").value = ${JSON.stringify(undo)}`);
  await click("undo");
  check("undoing the axiom restores coherence", /^Undo: /.test(await status()) && (await evaluate(`document.querySelector("#kpis div:nth-child(4) dd").textContent.startsWith("0 ")`)), await status());
  await evaluate(`location.hash = "#query"`);
  await until(`!document.getElementById("query").hidden`, "the query view");
  check("SPARQL is available", (await evaluate(`!document.querySelector("#query input[value=sparql]").disabled`)) === true);
  await evaluate(`document.querySelector("#query input[value=sparql]").click()`);
  await until(`document.getElementById("run-query") !== null`, "the SPARQL view");
  await click("run-query");
  check("a SPARQL query runs on the viewed version", /rows? in/.test(await status()), await status());
  await evaluate(`location.hash = "#export"`);
  await until(`!document.getElementById("export").hidden`, "the export view");
  await click("run-export");
  check("the export carries the provenance", (await evaluate(`document.getElementById("export-text").value.includes('attr:provenance "alice"')`)) === true, await status());
  await evaluate(`location.hash = "#history"`);
  await until(`!document.getElementById("history").hidden`, "the history view");
  const rows = await evaluate(`document.querySelectorAll("#history table tbody tr").length`);
  check("the history lists every version", rows === (await evaluate(`window.studio.order.length`)), String(rows));

  // Accessibility audit of what is on screen in every view.
  for (const view of views) {
    await evaluate(`location.hash = "#${view}"`);
    await until(`!document.getElementById(${JSON.stringify(view)}).hidden`, view);
    const audit = await evaluate(`(() => {
      const name = (e) => (e.getAttribute("aria-label") || e.textContent || e.title || "").trim();
      const labelled = (e) => e.labels?.length > 0 || e.getAttribute("aria-label") || e.getAttribute("aria-labelledby") || e.closest("label");
      const visible = (e) => e.offsetParent !== null || e.getClientRects().length > 0;
      const ids = [...document.querySelectorAll("[id]")].map((e) => e.id);
      return {
        unnamedButtons: [...document.querySelectorAll("button")].filter((b) => visible(b) && !name(b)).length,
        unlabelledFields: [...document.querySelectorAll("input, select, textarea")].filter((e) => visible(e) && !labelled(e)).map((e) => e.id || e.name),
        duplicateIds: ids.filter((id, i) => ids.indexOf(id) !== i),
        unnamedImages: [...document.querySelectorAll("svg")].filter((s) => visible(s) && !s.getAttribute("aria-label")).length,
        tabs: [...document.querySelectorAll("[role=tab]")].every((t) => document.getElementById(t.getAttribute("aria-controls"))),
      };
    })()`);
    check(`accessible names in ${view}`, audit.unnamedButtons === 0 && audit.unlabelledFields.length === 0 && audit.duplicateIds.length === 0 && audit.unnamedImages === 0 && audit.tabs, JSON.stringify(audit));
  }
  check("no request left the local server (works offline)", offsite.length === 0, offsite.join(", "));
  check("no request failed", failed.length === 0, failed.join(", "));
  check("no script error", errors.length === 0, errors.join(" | "));
  check("the page loaded its data and the Playground's engine", ["/demo/ontology/data/bundle.json", "/playground/chronograph.wasm"].every((p) => requests.includes(p)));
} catch (e) {
  problems.push(String(e?.stack ?? e));
  console.log(`not ok - ${e?.message ?? e}`);
} finally {
  proc.kill();
  server.close();
  await sleep(300);
  try {
    rmSync(profile, { recursive: true, force: true });
  } catch {
    // the browser may still hold its profile for a moment
  }
}
console.log(problems.length ? `${problems.length} of ${checks} checks failed` : `${checks} browser checks passed`);
process.exit(problems.length ? 1 : 0);
