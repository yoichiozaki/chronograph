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
//
// The browser, some ten processes and half a gigabyte, ends with its check, however that ends. It
// is asked to close (Browser.close), and what is left of it is killed: after the checks, whether they
// pass, fail or throw, after a signal, and at an exit from anywhere else. When this process is
// killed itself, the pipe between the two breaks, at which the browser closes as well.

import { spawn, spawnSync } from "node:child_process";
import { existsSync, mkdtempSync, readdirSync, readFileSync, rmSync, statSync, writeFileSync } from "node:fs";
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
const PROFILE = join(tmpdir(), "chronograph site browser ");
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
    this.ws.addEventListener("close", () => this.abandon("the browser is gone"));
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

  /** Fails every command that waits for a reply, for none will come. */
  abandon(reason) {
    for (const { fail } of this.pending.values()) fail(new Error(reason));
    this.pending.clear();
  }

  send(method, params = {}) {
    if (this.ws.readyState !== WebSocket.OPEN) return Promise.reject(new Error(`${method}: the browser is gone`));
    const id = this.next++;
    this.ws.send(JSON.stringify({ id, method, params }));
    return new Promise((ok, fail) => this.pending.set(id, { ok, fail }));
  }

  on(method, fn) {
    this.handlers.set(method, [...(this.handlers.get(method) ?? []), fn]);
  }
}

/** Removes the profiles that earlier checks left because their browser still held them. */
function sweep() {
  for (const name of readdirSync(tmpdir())) {
    const path = join(tmpdir(), name);
    try {
      if (path.startsWith(PROFILE) && Date.now() - statSync(path).mtimeMs > 3600e3) rmSync(path, { recursive: true, force: true });
    } catch {
      // Another check was faster.
    }
  }
}

/** Starts the browser with DevTools on a port of its own and on a pipe. The pipe breaks when this
 * process ends, and then the browser closes. `detached` makes a process group for `kill`, and on
 * Windows it keeps the browser out of the job object that would end it with Node, but by force: its
 * children can take minutes to notice that.
 *
 * @returns {{profile: string, close: () => Promise<void>, closeNow: () => void}} its profile
 *   directory; both functions ask the browser to close and kill what is left of it soon after */
function launch(path, flags) {
  sweep();
  const profile = mkdtempSync(PROFILE);
  const proc = spawn(path, ["--headless=new", "--remote-debugging-port=0", "--remote-debugging-pipe", `--user-data-dir=${profile}`, ...flags, "about:blank"], {
    stdio: ["ignore", "ignore", "ignore", "pipe", "pipe"],
    detached: true,
  });
  const [commands, replies] = proc.stdio.slice(3);
  for (const pipe of [commands, replies]) pipe.on("error", () => {}); // it broke: the browser has ended
  replies.resume();
  const closed = new Promise((ok) => replies.on("close", ok));
  const ended = new Promise((ok) => proc.on("exit", ok));
  const running = () => proc.pid !== undefined && proc.exitCode === null && proc.signalCode === null;
  const ask = () => running() && commands.write(`${JSON.stringify({ id: 1, method: "Browser.close" })}\0`);
  const kill = () => {
    try {
      if (running() && process.platform === "win32") spawnSync("taskkill", ["/PID", String(proc.pid), "/T", "/F"], { stdio: "ignore" });
      else if (running()) process.kill(-proc.pid, "SIGKILL");
      rmSync(profile, { recursive: true, force: true });
    } catch {
      // It ended in between, or still holds its profile: see sweep.
    }
  };
  const close = async () => {
    if (ask()) {
      // The browser closes within some 50 ms. Windows can need much longer to take its processes down.
      await Promise.race([closed, sleep(3000)]);
      await Promise.race([ended, sleep(500)]);
    }
    kill();
  };
  // In an exit handler nothing can be awaited, but what is written goes out.
  const closeNow = () => {
    if (ask()) Atomics.wait(new Int32Array(new SharedArrayBuffer(4)), 0, 0, 500);
    kill();
  };
  return { profile, close, closeNow };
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
  for (let i = 0; i < 600; i++) { // the first start on a busy machine has taken more than 20 s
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

/** The words in these elements that are broken in the middle, at the end of a line. */
const BROKEN = (selector) => `[...document.querySelectorAll(${JSON.stringify(selector)})].flatMap((e) => {
  const texts = document.createTreeWalker(e, NodeFilter.SHOW_TEXT), found = [];
  for (let n; (n = texts.nextNode()); ) {
    for (const { index, 0: word } of n.data.matchAll(/[\\p{L}\\p{N}]+/gu)) {
      const range = document.createRange();
      range.setStart(n, index);
      range.setEnd(n, index + word.length);
      if (new Set([...range.getClientRects()].map((r) => Math.round(r.top))).size > 1) found.push(word);
    }
  }
  return found;
})`;

/**
 * Runs the checks of one page and exits with their result.
 *
 * @param {{name: string, site: string, needs: string[], size?: [number, number], flags?: string[]}} page
 *   what is checked, the built site's directory, the files it must contain, the window size and
 *   further command-line flags of the browser
 * @param {(t: object) => Promise<void>} body the checks: `t.open(path)`, `t.evaluate(js)`,
 *   `t.until(js, label)`, `t.key(name, {shift})`, `t.text(characters)`, `t.mouse(type, x, y)`, `t.touch(type, ...[x, y])`,
 *   `t.check(label, ok, detail)`, `t.audit(label)`, `t.broken(selector)` (words cut in two by a line break),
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
  // What goes wrong outside `body` counts as well, and the checks still come to their end.
  for (const event of ["uncaughtException", "unhandledRejection"]) process.on(event, (e) => check("no error outside the checks", false, String(e?.stack ?? e)));

  const { server, requests, missing, port } = await serve(site);
  const { profile, close, closeNow } = launch(browser, [
    "--no-first-run",
    "--no-default-browser-check",
    "--disable-extensions",
    "--disable-background-networking",
    "--disable-component-update",
    `--window-size=${size.join(",")}`,
    ...flags,
    ...(process.env.CHRONOGRAPH_BROWSER_FLAGS ?? "").split(" ").filter(Boolean),
  ]);
  process.on("exit", closeNow);
  for (const signal of ["SIGINT", "SIGTERM", "SIGHUP"]) {
    process.once(signal, async () => {
      console.log(`not ok - stopped by ${signal}`);
      await close();
      process.exit(1);
    });
  }

  let cdp;
  try {
    cdp = new Cdp(await pageTarget(await devtoolsPort(profile)));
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
    cdp.on("Inspector.targetCrashed", () => cdp.abandon("the page crashed"));
    await Promise.all(["Network", "Runtime", "Log", "Page", "Inspector"].map((domain) => cdp.send(`${domain}.enable`)));
    /** The value of an expression in the page. With `steps` it can be a script with `await` at its top. */
    const evaluate = async (expression, { steps = false } = {}) => {
      let out = await cdp.send("Runtime.evaluate", { expression, awaitPromise: true, returnByValue: !steps, replMode: steps });
      // A script gives its last value as it is, also if that is a promise.
      if (out.result?.objectId && !out.exceptionDetails) out = await cdp.send("Runtime.callFunctionOn", { objectId: out.result.objectId, functionDeclaration: "function () { return this; }", awaitPromise: true, returnByValue: true });
      if (out.exceptionDetails) throw Object.assign(new Error(`${expression}: ${out.exceptionDetails.exception?.description ?? out.exceptionDetails.text}`), { inPage: true });
      return out.result.value;
    };
    // An expression that fails is not true yet: what it reads can still be missing in the page.
    const until = async (expression, label, timeout = 60000) => {
      const t0 = Date.now();
      let failure;
      while (Date.now() - t0 < timeout) {
        failure = undefined;
        try {
          if (await evaluate(expression)) return true;
        } catch (e) {
          if (!e.inPage) throw e;
          failure = e;
        }
        await sleep(50);
      }
      throw new Error(`timed out waiting for ${label}`, { cause: failure });
    };
    const key = async (k, { shift = false } = {}) => {
      // Links and summaries follow Enter only when it carries its character.
      const more = k === "Enter" ? { text: "\r" } : {};
      for (const type of ["keyDown", "keyUp"]) await cdp.send("Input.dispatchKeyEvent", { type, key: k, code: k === " " ? "Space" : k, windowsVirtualKeyCode: KEYS[k], modifiers: shift ? 8 : 0, ...(type === "keyDown" ? more : {}) });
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
    const broken = (selector) => evaluate(BROKEN(selector));
    await body({ open, evaluate, until, key, text, mouse, touch, check, audit, broken, emulate, before, shot, sleep, requests, note: (text) => console.log(`# ${text}`) });
    check("no request left the local server (works offline)", offsite.length === 0, offsite.join(", "));
    check("no request failed", failed.length + missing.length === 0, [...failed, ...missing.map((path) => `404 ${path}`)].join(", "));
    check("no script error", errors.length === 0, errors.join(" | "));
  } catch (e) {
    check("the checks come to their end", false, [e?.stack ?? e, e?.cause].filter(Boolean).join(" because of "));
  } finally {
    cdp?.pending.clear(); // nobody waits for these
    await close();
    process.off("exit", closeNow);
    server.close();
  }
  console.log(problems.length ? `${problems.length} of ${checks} checks failed` : `${checks} browser checks passed`);
  process.exit(problems.length ? 1 : 0);
}
