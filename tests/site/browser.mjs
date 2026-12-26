// Shared harness of the browser checks (the *_browser.mjs files next to it),
// with no dependencies: a local HTTP server for the built site and a Chromium-family browser
// (Chrome, Edge or Chromium) started headless and driven through the Chrome DevTools Protocol over
// Node's WebSocket client.
//
// The browser is found through CHROME_PATH or the usual install locations; without one a check is
// skipped (exit 0), unless CHRONOGRAPH_REQUIRE_BROWSER=1. Every check fails on an exception, a
// console error, a failed request or a request that leaves the local server: the site must work
// offline. No scripts/verify.py profile runs these checks; the Pages workflow does, before
// deploying (see docs/verification.md).

import { spawn } from "node:child_process";
import { existsSync, mkdtempSync, readFileSync, rmSync, statSync, writeFileSync } from "node:fs";
import { createServer } from "node:http";
import { tmpdir } from "node:os";
import { extname, join, normalize, resolve, sep } from "node:path";
import { setTimeout as sleep } from "node:timers/promises";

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
  ".png": "image/png",
  ".jpg": "image/jpeg",
};
const KEYS = { " ": 32, ArrowDown: 40, ArrowLeft: 37, ArrowRight: 39, ArrowUp: 38, End: 35, Enter: 13, Escape: 27, Home: 36, PageDown: 34, PageUp: 33, Tab: 9 };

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
  // Requests of workers do not show up in the page's own network events.
  const missing = [];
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
      // Also /favicon.ico, which browsers ask for when a page names no icon.
      missing.push(url.pathname);
      res.writeHead(404).end();
      return;
    }
    res.writeHead(200, { "content-type": TYPES[extname(path)] ?? "application/octet-stream", "cache-control": "no-store" });
    res.end(readFileSync(path));
  });
  return new Promise((ok) => server.listen(0, "127.0.0.1", () => ok({ server, requests, missing, port: server.address().port })));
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

/** Accessible names, labels and IDs of what is on screen (evaluated in the page). */
const AUDIT = `(() => {
  const name = (e) => (e.getAttribute("aria-label") || e.textContent || e.title || "").trim();
  const labelled = (e) => e.labels?.length > 0 || e.getAttribute("aria-label") || e.getAttribute("aria-labelledby") || e.closest("label");
  const visible = (e) => e.offsetParent !== null || e.getClientRects().length > 0;
  const ids = [...document.querySelectorAll("[id]")].map((e) => e.id);
  return {
    unnamedButtons: [...document.querySelectorAll("button")].filter((b) => visible(b) && !name(b)).length,
    unlabelledFields: [...document.querySelectorAll("input, select, textarea")].filter((e) => visible(e) && !labelled(e)).map((e) => e.id || e.name),
    duplicateIds: ids.filter((id, i) => ids.indexOf(id) !== i),
    unnamedImages: [...document.querySelectorAll("svg")].filter((s) => visible(s) && !s.getAttribute("aria-label") && !s.closest("[aria-hidden=true]")).length,
    danglingTabs: [...document.querySelectorAll("[role=tab]")].filter((t) => !document.getElementById(t.getAttribute("aria-controls"))).length,
  };
})()`;

/**
 * Runs the checks of one page and exits with their result.
 *
 * @param {{name: string, site: string, needs: string[], size?: [number, number], flags?: string[]}} page
 *   what is checked, the built site's directory, the files it must contain, the window size and
 *   further command-line flags of the browser
 * @param {(t: object) => Promise<void>} body the checks: `t.open(path)`, `t.evaluate(js)`,
 *   `t.until(js, label)`, `t.key(name)`, `t.text(characters)`, `t.mouse(type, x, y)`, `t.touch(type, ...[x, y])`,
 *   `t.check(label, ok, detail)`, `t.audit(label)`,
 *   `t.emulate({size, scale, features})`, `t.before(js)` (runs before the scripts of every page
 *   opened later, until the function it returns is called), `t.shot(file)`, `t.sleep(ms)`,
 *   `t.requests`, `t.note(text)`
 */
export async function browserChecks({ name, site: directory, needs, size = [1366, 900], flags = [] }, body) {
  const site = resolve(directory);
  const browser = browserPath();
  if (!browser) {
    const message = "SKIP: no Chromium-family browser found (set CHROME_PATH)";
    const required = process.env.CHRONOGRAPH_REQUIRE_BROWSER === "1";
    console[required ? "error" : "log"](message);
    process.exit(required ? 1 : 0);
  }
  if (!needs.every((file) => existsSync(join(site, file)))) {
    console.error(`error: ${site} is not a built site (run scripts/build_site.py first)`);
    process.exit(1);
  }
  const { server, requests, missing, port } = await serve(site);
  const profile = mkdtempSync(join(tmpdir(), "chronograph site browser "));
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
      `--window-size=${size.join(",")}`,
      ...flags,
      ...(process.env.CHRONOGRAPH_BROWSER_FLAGS ?? "").split(" ").filter(Boolean),
      "about:blank",
    ],
    { stdio: "ignore" },
  );
  const problems = [];
  let checks = 0;
  const check = (label, ok, detail = "") => {
    checks += 1;
    if (ok) console.log(`ok - ${name} in ${browser.split(/[\\/]/).at(-1)}: ${label}`);
    else {
      problems.push(`${label}${detail ? `: ${detail}` : ""}`);
      console.log(`not ok - ${label}${detail ? `: ${detail}` : ""}`);
    }
  };

  try {
    const cdp = new Cdp(await pageTarget(await devtoolsPort(profile)));
    await cdp.open();
    const offsite = [], failed = [], errors = [];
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
      if (entry.level === "error") errors.push(entry.text);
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
        await sleep(50);
      }
      throw new Error(`timed out waiting for ${label}`);
    };
    const key = async (k) => {
      // Links and summaries follow Enter only when it carries its character.
      const more = k === "Enter" ? { text: "\r" } : {};
      for (const type of ["keyDown", "keyUp"]) await cdp.send("Input.dispatchKeyEvent", { type, key: k, code: k === " " ? "Space" : k, windowsVirtualKeyCode: KEYS[k], ...(type === "keyDown" ? more : {}) });
    };
    const text = async (characters) => {
      for (const c of characters) {
        await cdp.send("Input.dispatchKeyEvent", { type: "keyDown", key: c, text: c });
        await cdp.send("Input.dispatchKeyEvent", { type: "keyUp", key: c });
      }
    };
    const audit = async (label) => {
      const found = await evaluate(AUDIT);
      check(label, Object.values(found).every((v) => (Array.isArray(v) ? v.length === 0 : v === 0)), JSON.stringify(found));
    };
    const emulate = async ({ size: [width, height] = size, scale = 1, features = {} }) => {
      await cdp.send("Emulation.setDeviceMetricsOverride", { width, height, deviceScaleFactor: scale, mobile: false });
      await cdp.send("Emulation.setEmulatedMedia", { features: Object.entries(features).map(([feature, value]) => ({ name: feature, value })) });
    };
    const shot = async (file) => writeFileSync(file, Buffer.from((await cdp.send("Page.captureScreenshot", { format: "png" })).data, "base64"));
    const open = (path) => cdp.send("Page.navigate", { url: `http://127.0.0.1:${port}/${path}` });
    const before = async (source) => {
      const { identifier } = await cdp.send("Page.addScriptToEvaluateOnNewDocument", { source });
      return () => cdp.send("Page.removeScriptToEvaluateOnNewDocument", { identifier });
    };
    const mouse = (type, x, y, more = {}) => cdp.send("Input.dispatchMouseEvent", { type, x, y, button: "left", clickCount: 1, ...more });
    const touch = (type, ...points) => cdp.send("Input.dispatchTouchEvent", { type, touchPoints: points.map(([x, y]) => ({ x, y })) });
    await body({ open, evaluate, until, key, text, mouse, touch, check, audit, emulate, before, shot, sleep, requests, note: (text) => console.log(`# ${text}`) });
    check("no request left the local server (works offline)", offsite.length === 0, offsite.join(", "));
    check("no request failed", failed.length + missing.length === 0, [...failed, ...missing.map((path) => `404 ${path}`)].join(", "));
    check("no script error", errors.length === 0, errors.join(" | "));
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
}
