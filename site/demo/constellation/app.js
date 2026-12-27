// The page of the Constellation demo: draws what the worker computes and passes on what the visitor
// wants. The network, its versions and its routes live in worker.js and network.js.
//
// SPDX-License-Identifier: MIT OR Apache-2.0

import { APPEARS, CHANGES, Constellation, inFibre, overGround } from "./orbits.js";
import { Globe } from "./globe.js";
import { FAILS } from "./history.js";
import { Cells, Strip, clockText } from "./strip.js";

const SECOND = 1_000_000;
const PLAY = "M8 5v14l11-7z";
const PAUSE = "M7 5h3.5v14H7zM13.5 5H17v14h-3.5z";
/** Cities offered first, and those whose routes are shown at the start. */
const HUBS = ["Tokyo", "London", "New York", "Singapore", "São Paulo", "Sydney", "Johannesburg", "Mumbai", "Los Angeles", "Cairo"];
const START = { source: "Tokyo", targets: ["London", "New York", "Singapore", "Mumbai", "Cairo", "Sydney", "São Paulo", "Johannesburg"] };
const ROUTE = [1.0, 0.72, 0.3];
const BRANCH = [1.0, 0.45, 0.38];
const CUT = [1.0, 0.2, 0.16];
/** The storm: this share of the satellites fails, one after the other, over this much time. */
const STORM = { share: 0.9, seconds: 240 };
/** Seconds of network time that stay open to rewind: fewer on small devices. */
const WINDOW = (navigator.deviceMemory ?? 8) <= 4 || matchMedia("(pointer: coarse)").matches ? 120 : 300;
/** The numbers are written this often at most, in ms. */
const NUMBERS = 160;
/** Engines warm up: how long a slow start is not held against the machine, in ms. */
const WARM = 6000;
/** Without a graphics card, drawing the globe takes this share of the time at most: the network
 * needs the processor. */
const SHARE = 0.3;
/** Not every browser says that it has none. Pictures that take longer than this, in ms, do. */
const SLOW = 45;

const $ = (id) => document.getElementById(id);
const all = (selector) => document.querySelectorAll(selector);
const app = $("app");
const still = matchMedia("(prefers-reduced-motion: reduce)");
const number = new Intl.NumberFormat("en-US");
const ms = (latency, digits = 2) => (latency / 1000).toFixed(digits);
const micro = (us) => `${us >= 99.95 ? number.format(Math.round(us)) : us.toFixed(1)}\u00a0µs`;

const earth = await (await fetch("earth.json")).json();
const net = new Constellation(earth.cities);
const cityNamed = (name) => earth.cities.findIndex(([n]) => n === name);
const nameOf = (city) => earth.cities[city][0];
const planeWith = (satellite) => net.planeOf.flatMap((plane, i) => (plane === net.planeOf[satellite] ? [i] : []));

const worker = new Worker(new URL("worker.js", import.meta.url), { type: "module" });
/** Commands are numbered. The worker decides what they mean in its state, which can be newer than the one
 * on display, and every frame names the last command in it. */
let asked = 0;
/** What the page says instead of the version on display if the last command named one that there is not. */
let refused = null;
function send(type, fields = {}) {
  refused = null;
  worker.postMessage({ type, n: ++asked, ...fields });
}
/** Whether the page shows what the last command has led to. */
const settled = () => frame.done === asked;
const strip = new Strip($("strip"));
const cells = new Cells($("cells"));
/** The width of the cell of a version in CSS pixels: more for fingers. */
const CELL = matchMedia("(pointer: coarse)").matches ? 18 : 10;
let globe = null;
try {
  globe = new Globe($("globe"), net, earth.land);
} catch (error) {
  console.warn(error);
}

/** What the worker sent last, and the parts of earlier messages that are still valid. */
let frame = null;
let curves = null;
let activity = [];
let playing = false;
/** Something on the page is out of date. */
let dirty = true;

worker.onmessage = ({ data }) => {
  if (data.type === "ready") return begin();
  if (data.type === "error") return broken(data.message);
  data.arrived = performance.now();
  frame = data;
  data.answers.forEach(hear);
  if (data.curves) [curves, activity] = [data.curves, data.activity];
  if (globe) {
    if (data.table) {
      globe.setLost(data.lost);
      globe.setTable(data.table, net.satellites + data.source);
    }
    if (data.flashes.length) globe.flash(data.flashes, data.arrived);
    drawRoutes();
  }
  dirty = true;
};
worker.onerror = (event) => broken(event.message || "the worker did not start");

function broken(message) {
  app.dataset.state = "broken";
  $("notice").textContent = `The engine stopped (${message}). Reload the page to start again.`;
  for (const control of app.querySelectorAll("button, select, input")) control.disabled = true;
}

/** What can only be done to a network that is there. Source, speed and mode can be chosen before. */
const NEEDS_NETWORK = ["play", "storm", "first-hop", "back", "forth", "version"];

function begin() {
  app.dataset.state = "running";
  for (const id of NEEDS_NETWORK) $(id).disabled = false;
  const wait = still.matches;
  play(!wait);
  if (!globe) $("notice").textContent = "This browser offers no WebGL 2, so the globe is not drawn. The network runs all the same.";
  else $("notice").textContent = wait ? "Press play to set it in motion." : "";
}

const say = (text) => ($("say").textContent = text);

/** What the worker answers to command `n`, in a frame that knows of it. */
function hear({ n, gone, target, missing }) {
  if (missing === undefined) {
    say(gone === null ? `No route leads to ${nameOf(target)}, so no satellite is taken out.` : `Satellite ${net.ids[gone]} is gone, on a branch.`);
  } else if (n === asked) {
    const { first, last } = frame;
    const those = first === last ? `only ${number.format(last)}` : `${number.format(first)} to ${number.format(last)}`;
    refused = `There is no version ${number.format(missing)}${frame.shown ? " on the branch" : ""}: ${those} can be opened.`;
    unspoken = 0;
    say(refused);
  }
}

// --- Commands

function play(on) {
  send("play", { playing: on });
  showPlaying(on);
}
/** The button shows at once what was asked for, and the pictures follow it. */
let since = 0;
function showPlaying(on) {
  if (on && !playing) since = performance.now();
  playing = on;
  $("play").setAttribute("aria-label", on ? "Pause" : "Play");
  $("play").querySelector("path").setAttribute("d", on ? PAUSE : PLAY);
  if (on && globe) $("notice").textContent = "";
}

/** To a moment, `{ time }`, or `by` microseconds further. */
function seek(where) {
  play(false);
  send("seek", where);
}

/** Shows a single version by its number, or the one `by` numbers further. What made it is read out once
 * this command, `unspoken`, has been carried out. */
let unspoken = 0;
function open(version) {
  play(false);
  send("open", { version });
  unspoken = asked;
}
function step(by) {
  play(false);
  send("step", { by });
  unspoken = asked;
}

function lose(losses, text) {
  send("lose", { losses });
  play(true);
  hideCard();
  say(text);
}

/** A new random order of the satellites every time. */
function storm() {
  const order = [...Array(net.satellites).keys()];
  for (let i = order.length - 1; i > 0; i--) {
    const j = Math.floor(Math.random() * (i + 1));
    [order[i], order[j]] = [order[j], order[i]];
  }
  const count = Math.round(STORM.share * order.length);
  const losses = order.slice(0, count).map((satellite, i) => ({ after: Math.round(((i + 1) * STORM.seconds * SECOND) / count), satellite }));
  lose(losses, "The storm begins, on a branch.");
}

function setSource(city) {
  send("source", { source: city });
  hideCard();
}

function setTarget(city) {
  send("target", { city });
  hideCard();
}

$("play").onclick = () => play(!playing);
$("live").onclick = () => {
  send("seek", { time: Number.MAX_SAFE_INTEGER });
  play(true);
};
$("speed").onchange = (event) => send("speed", { speed: Number(event.target.value) });
$("source").onchange = (event) => setSource(Number(event.target.value));
for (const input of all("input[name=mode]")) input.onchange = () => send("mode", { mode: input.value });
$("storm").onclick = storm;
$("first-hop").onclick = () => {
  send("cut");
  hideCard();
};
$("discard").onclick = () => {
  send("discard");
  say("The branch is dropped.");
};
for (const button of all("[data-line]")) button.onclick = () => send("show", { line: Number(button.dataset.line) });
document.addEventListener("visibilitychange", () => send("visible", { visible: !document.hidden }));

{
  const option = (city) => new Option(nameOf(city), city);
  const hubs = HUBS.map(cityNamed);
  const others = earth.cities.map((_, i) => i).filter((i) => !hubs.includes(i));
  others.sort((a, b) => nameOf(a).localeCompare(nameOf(b), "en"));
  const more = document.createElement("optgroup");
  more.label = "All others";
  more.append(...others.map(option));
  $("source").append(...hubs.map(option), more);
  $("source").value = cityNamed(START.source);
}

// --- The globe

const stage = { width: 1, height: 1 };
/** Somebody has turned or zoomed the globe. */
let turned = false;
function fit() {
  const box = $("stage").getBoundingClientRect();
  [stage.width, stage.height] = [box.width, box.height];
  if (globe) {
    globe.resize(box.width, box.height, Math.min(2, devicePixelRatio || 1));
    // Leaves room for the text in the corner, or above on narrow screens.
    globe.middle = box.width > 820 ? [0.12, -0.03] : [0, -0.11];
    if (!turned) globe.view.distance = box.width > 820 ? 5 : 5.5;
  }
  const line = $("strip").getBoundingClientRect();
  strip.resize(line.width, line.height, devicePixelRatio || 1);
  dirty = true;
}
new ResizeObserver(fit).observe(app);
// The cells get the room that the numbers beside them leave.
new ResizeObserver(([{ contentRect: { width, height } }]) => {
  cells.resize(width, height, devicePixelRatio || 1, CELL);
  dirty = true;
}).observe($("cells"));

function drawRoutes() {
  const color = frame.shown ? BRANCH : ROUTE;
  const chosenLast = [...frame.routes].sort((a, b) => (a.city === frame.target) - (b.city === frame.target));
  globe.setRoutes(
    chosenLast.map(({ city, path, broken }) => {
      const chosen = city === frame.target;
      return { path: broken ?? path, color: broken ? CUT : color.map((x) => x * (chosen ? 1 : 0.62)), width: chosen ? 2.3 : 1.25, packets: !broken };
    }),
  );
}

const labels = new Map();
function placeLabels() {
  // The source and the chosen city come first; a label that would cover another one is left out.
  const cities = [frame.source, frame.target, ...frame.routes.map((r) => r.city).filter((c) => c !== frame.target)];
  for (const [city, { element }] of labels) if (!cities.includes(city)) element.remove(), labels.delete(city);
  const taken = [];
  for (const city of cities) {
    let label = labels.get(city);
    if (!label) {
      const element = document.createElement("span");
      element.append(strong(nameOf(city)), document.createElement("em"));
      $("labels").append(element);
      labels.set(city, (label = { element, width: 0 }));
    }
    const { element } = label;
    const latency = frame.routes.find((r) => r.city === city)?.latency;
    const text = city === frame.source ? "" : latency == null ? "cut off" : `${ms(latency, 1)} ms`;
    if (element.lastChild.textContent !== text) {
      element.lastChild.textContent = text;
      label.width = 0;
    }
    element.className = city === frame.source ? "source" : city === frame.target ? "selected" : "";
    label.width ||= element.offsetWidth;
    const at = globe.project(globe.locate(net.satellites + city));
    const box = [at.x + 9, at.y - 11, at.x + 9 + label.width, at.y + 11];
    const visible = !at.hidden && taken.every((b) => box[0] >= b[2] || b[0] >= box[2] || box[1] >= b[3] || b[1] >= box[3]);
    element.style.visibility = visible ? "visible" : "hidden";
    if (!visible) continue;
    taken.push(box);
    element.style.transform = `translate(${box[0].toFixed(1)}px, ${box[1].toFixed(1)}px)`;
  }
}

function turn(dx, dy) {
  const { view } = globe;
  const degrees = globe.degreesPerPixel;
  view.longitude = ((((view.longitude - dx * degrees + 180) % 360) + 360) % 360) - 180;
  view.latitude = Math.max(-85, Math.min(85, view.latitude + dy * degrees));
  dirty = turned = true;
}

function zoom(factor) {
  globe.view.distance = Math.max(1.9, Math.min(9, globe.view.distance * factor));
  dirty = turned = true;
}

if (globe) {
  const canvas = $("globe");
  const pointers = new Map();
  let moved = 0;
  canvas.addEventListener("pointerdown", (event) => {
    canvas.setPointerCapture(event.pointerId);
    pointers.set(event.pointerId, [event.clientX, event.clientY]);
    if (pointers.size === 1) moved = 0;
    canvas.classList.add("turning");
  });
  canvas.addEventListener("pointermove", (event) => {
    const from = pointers.get(event.pointerId);
    if (!from) return;
    const to = [event.clientX, event.clientY];
    pointers.set(event.pointerId, to);
    const other = [...pointers].find(([id]) => id !== event.pointerId)?.[1];
    if (other) {
      const apart = (p) => Math.max(1, Math.hypot(p[0] - other[0], p[1] - other[1]));
      zoom(apart(from) / apart(to));
      moved = Infinity;
    } else {
      turn(to[0] - from[0], to[1] - from[1]);
      moved += Math.hypot(to[0] - from[0], to[1] - from[1]);
      if (moved > 5) hideCard();
    }
  });
  const release = (event) => {
    if (!pointers.delete(event.pointerId) || pointers.size) return;
    canvas.classList.remove("turning");
    if (event.type === "pointerup" && moved <= 5) choose(event);
  };
  canvas.addEventListener("pointerup", release);
  canvas.addEventListener("pointercancel", release);
  // The wheel scrolls the page until the globe has been clicked.
  canvas.addEventListener(
    "wheel",
    (event) => {
      if (document.activeElement !== canvas) return;
      event.preventDefault();
      zoom(Math.exp(event.deltaY * 0.0012));
    },
    { passive: false },
  );
  canvas.addEventListener("keydown", (event) => {
    const by = { ArrowLeft: [40, 0], ArrowRight: [-40, 0], ArrowUp: [0, 40], ArrowDown: [0, -40] }[event.key];
    if (by) turn(...by);
    else if (event.key === "+" || event.key === "=") zoom(0.85);
    else if (event.key === "-") zoom(1.18);
    else return;
    event.preventDefault();
  });
}

/** The city or satellite that the card tells of, `null` while it is closed. */
let about = null;
/** How far that is from the source, in the version on display. */
function distanceOf(node) {
  const latency = globe.latency(node);
  const away = latency === null ? "cut off" : `${ms(latency)} ms from ${nameOf(frame.source)}`;
  if (node < net.satellites) return `${net.shells[net.shellOf[node]].altitude} km up, ${away}.`;
  return node - net.satellites === frame.source ? "The routes start here." : `${away[0].toUpperCase()}${away.slice(1)}.`;
}
/** Opens a card for the city or satellite under the pointer. */
function choose(event) {
  if (!frame) return;
  const box = $("globe").getBoundingClientRect();
  const [x, y] = [event.clientX - box.left, event.clientY - box.top];
  const node = globe.pick(x, y, shown, event.pointerType === "touch" ? 24 : 14);
  if (node === null) return hideCard();
  const row = Object.assign(document.createElement("div"), { className: "row" });
  const button = (text, onclick) => row.append(Object.assign(document.createElement("button"), { type: "button", textContent: text, onclick }));
  let title;
  if (node >= net.satellites) {
    const city = node - net.satellites;
    title = nameOf(city);
    if (city !== frame.source) {
      button("Show its route", () => setTarget(city));
      button("Start the routes here", () => setSource(city));
    }
  } else {
    title = `Satellite ${net.ids[node]}`;
    const plane = planeWith(node);
    button("Take it out", () => lose([{ after: 0, satellite: node }], `Satellite ${net.ids[node]} is gone, on a branch.`));
    button(`Take out its orbit (${plane.length})`, () => lose(plane.map((satellite) => ({ after: 0, satellite })), "The orbit is empty, on a branch."));
  }
  const card = $("card");
  card.replaceChildren(
    Object.assign(document.createElement("h3"), { textContent: title }),
    Object.assign(document.createElement("p"), { textContent: distanceOf(node) }),
    ...(row.children.length ? [row] : []),
  );
  card.hidden = false;
  about = node;
  card.style.left = `${Math.max(8, Math.min(stage.width - card.offsetWidth - 8, x + 14))}px`;
  card.style.top = `${Math.max(8, Math.min(stage.height - card.offsetHeight - 8, y - 20))}px`;
}
function hideCard() {
  $("card").hidden = true;
  about = null;
}
addEventListener("keydown", (event) => event.key === "Escape" && hideCard());

// --- The timeline

{
  const canvas = $("strip");
  let dragging = false;
  const move = (event) => frame && seek({ time: strip.time(event.clientX - canvas.getBoundingClientRect().left) });
  canvas.addEventListener("pointerdown", (event) => {
    canvas.setPointerCapture(event.pointerId);
    dragging = true;
    move(event);
  });
  canvas.addEventListener("pointermove", (event) => dragging && move(event));
  for (const type of ["pointerup", "pointercancel"]) canvas.addEventListener(type, () => (dragging = false));
  canvas.addEventListener("keydown", (event) => {
    if (!frame) return;
    const by = { ArrowLeft: -1, ArrowRight: 1, ArrowDown: -1, ArrowUp: 1, PageDown: -15, PageUp: 15 }[event.key];
    if (by) seek({ by: by * SECOND });
    else if (event.key === ",") step(-1);
    else if (event.key === ".") step(1);
    else if (event.key === "Home") seek({ time: 0 });
    else if (event.key === "End") seek({ time: Number.MAX_SAFE_INTEGER });
    else if (event.key === " " || event.key === "Enter") play(!playing);
    else return;
    event.preventDefault();
  });
}

// Single versions: buttons, a number, and a cell for each around the one on display.

/** Somebody is writing a number. */
let typing = false;
{
  $("back").onclick = () => step(-1);
  $("forth").onclick = () => step(1);
  const field = $("version");
  field.oninput = () => (typing = true);
  // Then the field shows the version on display again, also if it was left empty.
  field.onblur = () => ([typing, dirty] = [false, true]);
  field.onchange = () => {
    if (field.value !== "") open(Number(field.value));
    [typing, dirty] = [false, true];
  };
  const canvas = $("cells");
  const under = (event) => cells.at(event.clientX - canvas.getBoundingClientRect().left);
  canvas.addEventListener("pointermove", (event) => {
    const version = under(event);
    canvas.style.cursor = version === null ? "" : "pointer";
    canvas.title = version === null ? "" : `Version ${number.format(version)}`;
  });
  canvas.addEventListener("click", (event) => {
    const version = under(event);
    if (version !== null) open(version);
  });
}

const COLORS = {
  line: "#ffb84d",
  other: "#8492ad",
  branch: "#ff7d6b",
  cut: "#ff4d40",
  bars: "#2f4468",
  grid: "#1b2740",
  text: "#94a1b8",
  live: "#e9eef7",
  head: "#7cc4ff",
  appear: "#72ffcc",
  vanish: "#ff4d40",
  change: "#6d8fc7",
};

function drawStrip() {
  const end = Math.max(...frame.lines.map((l) => l.time));
  const lines = curves.map((curve, i) => ({ curve, begin: frame.lines[i]?.begin ?? 0, end: frame.lines[i]?.time ?? end }));
  strip.draw({ from: end - WINDOW * SECOND, to: end, clock: frame.time, lines, shown: frame.shown, activity, live: frame.live }, COLORS);
  cells.draw(frame.around ?? null, frame.version, COLORS);
}

// --- Numbers

const strong = (text, color) => {
  const element = document.createElement("b");
  element.textContent = text;
  if (color) element.style.color = color;
  return element;
};
/** Replaces the content of an element only when its text differs. */
function write(element, ...parts) {
  const text = parts.map((p) => (typeof p === "string" ? p : p.textContent)).join("");
  if (element.textContent !== text) element.replaceChildren(...parts);
}

const rows = new Map();
function drawTable() {
  const cities = frame.routes.map((r) => r.city);
  if (cities.join() !== [...rows.keys()].join()) {
    rows.clear();
    for (const city of cities) {
      const row = document.createElement("tr");
      row.onclick = () => setTarget(city);
      for (let i = 0; i < 4; i++) row.append(Object.assign(document.createElement("td"), { className: i ? "num" : "" }));
      row.firstChild.append(Object.assign(document.createElement("button"), { type: "button", textContent: nameOf(city) }));
      rows.set(city, row);
    }
    $("routes").replaceChildren(...rows.values());
  }
  for (const { city, latency, path } of frame.routes) {
    const row = rows.get(city);
    row.classList.toggle("selected", city === frame.target);
    row.querySelector("button").setAttribute("aria-pressed", city === frame.target);
    write(row.children[1], latency === null ? "cut off" : `${ms(latency)} ms`);
    write(row.children[2], `${ms(inFibre(overGround(earth.cities[frame.source], earth.cities[city])), 1)} ms`);
    write(row.children[3], path.length ? String(path.length - 1) : "–");
    row.children[1].classList.toggle("cut", latency === null);
  }
}

/** Once a command has been carried out, the controls show what the worker made of it. Later they are left
 * alone: somebody may have opened a list and be about to choose. */
let confirmed = 0;
function drawControls() {
  if (!settled() || confirmed === asked) return;
  confirmed = asked;
  if (playing !== frame.playing) showPlaying(frame.playing);
  $("source").value = frame.source;
  $("speed").value = frame.speed;
  document.querySelector(`input[name=mode][value="${frame.mode}"]`).checked = true;
}

function drawNumbers() {
  const { stats, lines, mode, shown: line } = frame;
  const versions = frame.kept === 1 ? "version" : "versions";
  app.dataset.shown = line;
  drawControls();
  if (playing && frame.live) {
    const round = frame.rate > 5000 ? 100 : 10;
    write($("rate"), number.format(Math.round(frame.rate / round) * round));
    write($("rate-unit"), `versions per second, ${mode === "refresh" ? "with routes up to 15 seconds old" : "each with exact routes"}`);
  } else {
    write($("rate"), number.format(frame.kept));
    write($("rate-unit"), `${versions} can be opened${line ? " on the branch" : ""}, by time or by number${frame.first ? ` from ${number.format(frame.first)} on` : ""}`);
  }
  // The same on the stage, where the panel is not beside it.
  write($("pulse"), $("rate").textContent);
  write($("pulse-unit"), playing && frame.live ? "versions per second" : `${versions} to open`);
  write($("per-version"), stats.perVersion ? micro(stats.perVersion) : "–");
  write($("from-scratch"), stats.fromScratch ? micro(stats.fromScratch) : "–");
  write($("versions"), number.format(frame.versions));
  write($("kept"), number.format(frame.kept));
  write($("memory"), `${Math.round(frame.memory / 1e6)}\u00a0MB`);
  $("checked").classList.toggle("wrong", stats.wrong > 0);
  if (stats.wrong) write($("checked"), `${number.format(stats.wrong)} latencies differ from a fresh computation.`);
  else write($("checked"), stats.checks && mode !== "refresh" ? `Compared ${stats.checks === 1 ? "once" : `${number.format(stats.checks)} times`} with a fresh computation: no difference.` : "");

  const pace = frame.achieved >= 9.95 ? frame.achieved.toFixed(0) : frame.achieved.toFixed(1);
  const full = frame.speed >= 1000;
  const warm = mode === "recompute" || performance.now() - since > WARM;
  const slow = playing && frame.live && warm && !full && frame.achieved < 0.9 * frame.speed;
  write($("pace"), !playing ? "paused" : full ? `${pace} times real time` : slow ? `only ${pace}× on this machine` : `${frame.speed} times real time`);
  if (frame.live && document.activeElement === $("live")) $("play").focus();
  $("live").disabled = frame.live;
  write($("live"), frame.live ? "live" : "to the newest");
  drawVersion();

  // Nothing is measured yet just after the start or a change of the mode.
  const cost = stats.perVersion ? strong(micro(stats.perVersion)) : null;
  if (mode === "follow") {
    write($("mode-note"), "Every change moves the table on to the next version", ...(cost ? [", in ", cost] : []), ". It is exact in all of them.");
  } else if (mode === "recompute") {
    write($("mode-note"), "Just as exact, but every change takes ", cost ?? "as long as a table from scratch", ". The network runs at ", strong(`${pace}×`), slow ? ` instead of ${frame.speed}×.` : ".");
  } else {
    const { cut, share } = frame.outage;
    const [be, until] = frame.live ? [cut === 1 ? "is" : "are", " on average."] : [cut === 1 ? "was" : "were", " on average until then."];
    write($("mode-note"), "Until the next refresh, links on its routes disappear. ", strong(`${cut} of ${earth.cities.length - 1} cities`), ` ${be} cut off ${frame.live ? "now" : "at this moment"}, `, strong(`${(100 * share).toFixed(0)}%`), until);
  }

  for (const element of all("[data-source]")) write(element, nameOf(frame.source));
  for (const element of all("[data-target]")) write(element, nameOf(frame.target));
  if (about !== null) write($("card").querySelector("p"), distanceOf(about));
  $("branch-row").hidden = lines.length < 2;
  for (const button of all("[data-line]")) button.setAttribute("aria-pressed", Number(button.dataset.line) === line);
  drawBranch();

  const title = [strong(`${nameOf(frame.source)} to ${nameOf(frame.target)}`), mode === "refresh" ? ", latency on the route of the last refresh" : ", latency at every version"];
  if (lines.length > 1) title.push(": ", strong("as it is", line ? COLORS.other : COLORS.line), " and ", strong("with the failures", COLORS.branch));
  if (!frame.live && frame.opened !== null) title.push(`. Version ${number.format(frame.version)} was opened in ${frame.opened < 1 ? "less than a millisecond" : `${Number(frame.opened.toFixed(1))} ms`}.`);
  else if (!playing) title.push(". Drag to go back.");
  write($("strip-title"), ...title);

  const slider = $("strip");
  slider.setAttribute("aria-valuemin", Math.floor(lines[line].oldest / SECOND));
  slider.setAttribute("aria-valuemax", Math.ceil(lines[line].time / SECOND));
  slider.setAttribute("aria-valuenow", Math.round(frame.time / SECOND));
  slider.setAttribute("aria-valuetext", `${clockText(frame.time)}, version ${number.format(frame.version)}${frame.live ? ", live" : ""}`);
}

/** The number of the version on display, and what made it. */
function drawVersion() {
  const { version, first, last, change } = frame;
  const field = $("version");
  [field.min, field.max] = [first, last];
  if (!typing && settled() && !(frame.playing && document.activeElement === field)) field.value = version;
  write($("newest"), number.format(last));
  // Not `disabled`, which would take the focus away at the ends.
  $("back").setAttribute("aria-disabled", version <= first);
  $("forth").setAttribute("aria-disabled", version >= last);
  const speak = unspoken > 0 && frame.done >= unspoken;
  if (speak) unspoken = 0;
  $("change").classList.toggle("wrong", refused !== null);
  if (refused !== null) {
    write($("change"), refused);
    return;
  }
  if (!change) {
    write($("change"), "Pause to go from one version to the next.");
    return;
  }
  const { time, place, of, kind } = change;
  const what = describe(change);
  const when = kind === null ? "" : ` at ${clockText(time, 6)}${of > 1 ? `, ${place} of ${of} in this microsecond` : ""}`;
  write($("change"), strong(what), when);
  if (speak) say(`Version ${number.format(version)}: ${what}${when}`);
}

function describe({ kind, a, b, before, after, links }) {
  if (kind === null) return "The launch";
  if (kind === FAILS) return `${net.ids[a]} fails with ${links === 1 ? "1 link" : `${links} links`}`;
  const link = `${net.ids[a]} – ${net.ids[b]}`;
  if (kind === APPEARS) return `${link} appears, ${ms(after)} ms`;
  return kind === CHANGES ? `${link}: ${ms(before)} → ${ms(after)} ms` : `${link} disappears`;
}

function drawBranch() {
  const { lines, comparison } = frame;
  if (lines.length < 2) {
    write($("branch-note"), "They fail on a branch. The network as it is goes on beside it.");
    return;
  }
  const gone = lines[1].lost;
  const parts = [strong(`${number.format(gone)} of ${number.format(net.satellites)} satellites`), gone === 1 ? " is gone. " : " are gone. "];
  if (comparison) {
    const { longer, cut, extra } = comparison;
    if (longer === 1) parts.push(strong("1 city"), ` is ${ms(extra)} ms further away`, cut ? ", " : ".");
    else if (longer) parts.push(strong(`${longer} cities`), ` are ${ms(extra)} ms further away on average`, cut ? ", " : ".");
    if (cut) parts.push(strong(longer ? String(cut) : cut === 1 ? "1 city" : `${cut} cities`), cut === 1 ? " is cut off." : " are cut off.");
    if (!longer && !cut) parts.push("No route has become longer.");
  }
  write($("branch-note"), ...parts);
}

write($("window"), `${WINDOW / 60}\u00a0min`);

// --- Every picture

/** The date at network time 0 is now: day and night are where they really are. */
const launched = Date.now();
/** Network time on the globe. */
let shown = 0;
let before = performance.now();
let written = 0;
/** The time between two pictures, on average, and when the next one may be drawn. */
let interval = 0;
let rested = 0;
function draw(now) {
  requestAnimationFrame(draw);
  if (now < rested) return;
  const passed = Math.min(250, now - before);
  before = now;
  if (!frame) return;
  const moving = playing && frame.playing;
  if (globe && !globe.slow && moving && now - since > WARM) {
    interval += (Math.min(100, passed) - interval) * 0.05;
    if (interval > SLOW) {
      globe.slow = true;
      fit();
    }
  }
  if (moving) {
    // Between two messages the clock runs on at the pace of the last ones.
    const pace = 1000 * frame.achieved;
    const goal = frame.time + Math.min(120, now - frame.arrived) * pace;
    shown += passed * pace;
    if (Math.abs(goal - shown) > Math.max(SECOND, 250 * pace)) shown = goal;
    else shown += (goal - shown) * 0.12;
  } else {
    shown = frame.time;
  }
  if (moving || dirty || !still.matches) {
    if (globe) {
      const cost = globe.draw(shown, now, { date: launched, still: still.matches });
      rested = performance.now() + cost * (1 / SHARE - 1);
      placeLabels();
    }
    write($("clock"), clockText(shown, 1));
  }
  if (!dirty) return;
  dirty = false;
  if (curves) drawStrip();
  if (now - written > NUMBERS || !moving) {
    drawTable();
    drawNumbers();
    written = now;
  }
  worker.postMessage({ type: "drawn" });
}
requestAnimationFrame(draw);

// A reload may have kept what was chosen before.
send("start", {
  cities: earth.cities,
  targets: START.targets.map(cityNamed),
  seconds: WINDOW,
  engine: "../../playground/chronograph.wasm",
  source: Number($("source").value),
  mode: document.querySelector("input[name=mode]:checked").value,
  speed: Number($("speed").value),
  visible: !document.hidden,
});
