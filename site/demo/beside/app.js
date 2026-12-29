// The page "Side by side": what if a road were closed? Two workers ask that about every road of a town, each in its
// own way, and this file draws what they find, compares it, and lets the reader choose and close roads.
//
// SPDX-License-Identifier: MIT OR Apache-2.0

import { ByHand } from "./by_hand.js";
import { town } from "./town.js";
import { WithChronograph } from "./with_chronograph.js";

const ENGINE = "../../playground/chronograph.wasm";
/** A place that is cut off counts like one that is reached an hour later. */
const CUT_OFF = 3600;
/** Steps of the colours from "changes something" to "delays the whole town". */
const LEVELS = 32;
const RAMP = [[0, 107, 70, 216], [0.35, 194, 60, 192], [0.65, 251, 122, 60], [1, 255, 241, 160]];
const TOP = 5;

const $ = (id) => document.getElementById(id);
const app = $("app");
const style = getComputedStyle(app);
const colour = Object.fromEntries(["ground", "water", "untried", "none", "later", "never"].map((name) => [name, style.getPropertyValue(`--${name}`).trim()]));
const number = (n) => Math.round(n).toLocaleString("en-US");
const count = (n, one, many = `${one}s`) => `${number(n)} ${Math.round(n) === 1 ? one : many}`;
const seconds = (s) => (s < 9.95 ? `${s.toFixed(1)} s` : s < 119.5 ? `${number(s)} s` : `${number(s / 60)} min`);
/** Delays on the map, which are longer than waiting times: "41 seconds", "3 minutes". */
const delay = (s) => (s < 1 ? "less than a second" : s < 90 ? count(s, "second") : s < 5400 ? count(s / 60, "minute") : s < 172800 ? count(s / 3600, "hour") : count(s / 86400, "day"));

const levelColour = Array.from({ length: LEVELS + 1 }, (_, level) => {
  if (!level) return colour.none;
  const at = (level - 1) / (LEVELS - 1);
  const i = RAMP.findIndex(([end]) => end >= at) || 1;
  const [[from, ...a], [to, ...b]] = [RAMP[i - 1], RAMP[i]];
  return `rgb(${a.map((x, k) => Math.round(x + ((b[k] - x) * (at - from)) / (to - from))).join(" ")})`;
});

let net;
let run = 0;
/** What the page is doing: "loading", "running", "paused", "done" or "failed". */
let state = "loading";
let closed = [];
let chosen = null;
/** The roads in the order in which they are tried. */
let order;

const sides = ["hand", "chronograph"].map((which) => {
  const figure = document.querySelector(`[data-way="${which}"]`);
  const part = (name) => figure.querySelector(`[data-${name}]`);
  const side = {
    which,
    figure,
    roads: part("roads"),
    over: part("over"),
    time: part("time"),
    left: part("left"),
    tried: part("tried"),
    bar: figure.querySelector("progress"),
    worker: new Worker(new URL("worker.js", import.meta.url), { type: "module" }),
  };
  side.worker.onmessage = ({ data }) => received(side, data);
  side.worker.onerror = (event) => fail(event.message ?? "a worker did not start");
  side.roads.addEventListener("click", (event) => choose(nearest(side, event)));
  return side;
});
const [hand, chronograph] = sides;

function setState(next) {
  state = next;
  app.dataset.state = next;
  $("go").textContent = next === "paused" ? "Go on" : "Pause";
  $("go").disabled = !["running", "paused"].includes(next);
}

function fail(message) {
  setState("failed");
  for (const { worker } of sides) worker.postMessage({ type: "stop" });
  $("verdict").textContent = `This did not work: ${message}`;
}

/** Tries all roads again, in a town of this size with the closed roads. */
function begin(size = net.side, paused = matchMedia("(prefers-reduced-motion: reduce)").matches) {
  if (net?.side !== size) [net, closed] = [town(size), []];
  run++;
  order = net.order.filter((road) => !closed.includes(road));
  $("browse").max = order.length;
  for (const side of sides) {
    Object.assign(side, { done: 0, spent: 0, late: new Int32Array(order.length), lost: new Int32Array(order.length), delay: new Float64Array(order.length), seen: null });
    delete side.figure.dataset.done;
    side.worker.postMessage({ type: "start", run, which: side.which, side: size, closed, wasm: ENGINE, go: !paused && !document.hidden });
  }
  agreed = { roads: 0, wrong: 0 };
  setState(paused ? "paused" : "running");
  $("verdict").textContent = "Both sides try the same roads, from the fire station outwards.";
  $("top").replaceChildren(Object.assign(document.createElement("li"), { textContent: "They are known as soon as one side is done." }));
  $("concerned").textContent = "";
  choose(null);
  showClosed();
  resize();
  for (const side of sides) figures(side);
}

/** How many roads both sides have tried, and how many of them with different answers: there should be none. */
let agreed;

function compare() {
  const both = Math.min(hand.done, chronograph.done);
  for (let i = agreed.roads; i < both; i++) {
    if (["late", "lost", "delay"].some((what) => hand[what][i] !== chronograph[what][i])) agreed.wrong++;
  }
  agreed.roads = both;
}

function received(side, data) {
  if (data.type === "error") return fail(data.message);
  if (data.run !== run || state === "failed") return;
  if (data.type === "seen") {
    if (data.road !== chosen) return;
    side.seen = data.changes;
    drawOver(side);
    tell();
    return;
  }
  side.spent = data.spent;
  if (data.type === "tried") {
    for (const what of ["late", "lost", "delay"]) side[what].set(data[what], data.from);
    side.done = data.from + data.late.length;
    paint(side, data.from, side.done);
    compare();
    if (side.done === order.length) finish(side);
  }
  figures(side);
}

function finish(side) {
  side.figure.dataset.done = "";
  // Until now the roads came in portions, each on top of those before. Drawn as a whole, equal answers make equal maps.
  if (side.view) drawAll(side);
  const other = side === hand ? chronograph : hand;
  if (other.done < order.length) {
    const more = other.done ? (other.spent / other.done) * (order.length - other.done) : 0;
    const [name, rest] = side === hand ? ["The program by hand", "Chronograph needs"] : ["Chronograph", "By hand it takes"];
    $("verdict").textContent = `${name} is done after ${seconds(side.spent / 1000)}. ${rest}${more ? ` about ${seconds(more / 1000)}` : ""} more.`;
    showTop(side);
    return;
  }
  setState("done");
  const [slow, fast] = [hand.spent / 1000, chronograph.spent / 1000];
  const same = agreed.wrong
    ? `The two sides disagree about ${count(agreed.wrong, "road")}. That must not happen: please report it.`
    : `The same answer for all ${number(order.length)} roads. By hand: ${seconds(slow)}, with Chronograph: ${seconds(fast)}.`;
  const times = slow / fast;
  const words = times > 1.5 ? ` That is ${times < 9.5 ? times.toFixed(1) : number(times)} times as fast.` : " A town this small needs nothing better than Dijkstra's algorithm. Choose a larger one.";
  $("verdict").textContent = agreed.wrong ? same : same + words;
}

/** The figures above a map. */
function figures(side) {
  const { done, spent } = side;
  side.time.textContent = seconds(spent / 1000);
  const left = done && done < order.length ? (spent / done) * (order.length - done) : 0;
  side.left.textContent = left > 500 ? `${seconds(left / 1000)} to go` : done === order.length ? "done" : "";
  side.bar.value = done / order.length;
  side.tried.textContent = `${number(done)} of ${number(order.length)} roads${spent > 20 && done ? `, ${number((1000 * done) / spent)} per second` : ""}`;
}

/** What it costs all places together if this road is closed, in seconds, by its place in the order. */
const effect = (side, i) => side.delay[i] / 10 + CUT_OFF * side.lost[i];

function showTop(side) {
  // One piece of each street, avenue and bridge.
  const names = new Set();
  const found = [];
  for (const i of [...order.keys()].sort((i, j) => effect(side, j) - effect(side, i) || i - j)) {
    if (found.length === TOP) break;
    const [name] = net.name(order[i]).split(",");
    if (!names.has(name)) found.push(i);
    names.add(name);
  }
  const places = [side.late, side.lost].reduce((sum, all) => all.reduce((a, b) => a + b, sum), 0);
  $("top").replaceChildren(...found.map((i) => {
    const [li, button, text] = ["li", "button", "span"].map((name) => document.createElement(name));
    Object.assign(button, { type: "button", textContent: net.name(order[i]), onclick: () => choose(order[i]) });
    button.dataset.road = order[i];
    button.setAttribute("aria-pressed", String(order[i] === chosen));
    text.textContent = `${count(side.late[i], "place")} later${side.lost[i] ? `, ${number(side.lost[i])} cut off` : ""}`;
    li.append(button, text);
    return li;
  }));
  const average = places / order.length;
  $("concerned").textContent = ` (on average those of ${average < 10 ? average.toFixed(1) : number(average)} places out of ${number(net.places)})`;
}

// --- a road ------------------------------------------------------------------------------------------------

/** The road next to the pointer, or null. */
function nearest(side, event) {
  const box = side.roads.getBoundingClientRect();
  const { left, top, scale } = side.view;
  const [px, py] = [(event.clientX - box.left) / scale + left, (event.clientY - box.top) / scale + top];
  let [best, least] = [null, Math.max(1, 14 / scale) ** 2];
  net.roads.forEach(([a, b], road) => {
    if (closed.includes(road)) return;
    const [ax, ay, bx, by] = [net.x[a], net.y[a], net.x[b] - net.x[a], net.y[b] - net.y[a]];
    const t = Math.min(1, Math.max(0, ((px - ax) * bx + (py - ay) * by) / (bx * bx + by * by)));
    const far = (ax + t * bx - px) ** 2 + (ay + t * by - py) ** 2;
    if (far < least) [best, least] = [road, far];
  });
  return best;
}

function choose(road) {
  chosen = road;
  for (const side of sides) {
    side.seen = null;
    if (road !== null) side.worker.postMessage({ type: "look", run, road });
    if (side.view) drawOver(side);
  }
  for (const button of $("top").querySelectorAll("button")) button.setAttribute("aria-pressed", String(Number(button.dataset.road) === road));
  $("close").hidden = road === null;
  $("road").textContent = road === null ? "Choose a road" : net.name(road);
  $("browse").value = road === null ? 0 : order.indexOf(road) + 1;
  $("browse").setAttribute("aria-valuetext", $("road").textContent);
  $("effect").textContent = road === null ? "Use the arrow keys on the slider, click a road on a map, or choose one from the list. Then close it for good: what matters most after that?" : "…";
}

/** What the chosen road is about, as soon as one side has answered. */
function tell() {
  const [first, second] = sides.map(({ seen }) => seen).filter(Boolean);
  if (second && JSON.stringify(first) !== JSON.stringify(second)) {
    $("effect").textContent = "The two sides disagree about this road. That must not happen: please report it.";
    return;
  }
  const later = first.filter(([, , then]) => then !== null).map(([, now, then]) => (then - now) / 10);
  const never = first.length - later.length;
  const parts = [];
  if (later.length) {
    const [mean, most] = [later.reduce((a, b) => a + b, 0) / later.length, later.reduce((a, b) => Math.max(a, b))];
    parts.push(`would reach ${count(later.length, "place")} later, by ${delay(mean)} on average${later.length > 1 ? ` and ${delay(most)} at most` : ""}`);
  }
  if (never) parts.push(`could not reach ${count(never, "place")} at all`);
  $("effect").textContent = parts.length ? `Without this road, the fire brigade ${parts.join(", and ")}.` : "Closing it changes nothing: no fastest way needs it.";
}

function reopen(road) {
  closed = closed.filter((other) => other !== road);
  begin();
  $("again").focus();
}

function showClosed() {
  $("closed").replaceChildren(...closed.map((road) => {
    const [li, button] = ["li", "button"].map((name) => document.createElement(name));
    Object.assign(button, { type: "button", textContent: "Open it again", onclick: () => reopen(road) });
    button.setAttribute("aria-label", `Open ${net.name(road)} again`);
    li.append(`${net.name(road)} is closed.`, button);
    return li;
  }));
}

// --- drawing ----------------------------------------------------------------------------------------------

function resize() {
  for (const side of sides) {
    const { width } = side.roads.getBoundingClientRect();
    if (!width || !net) continue;
    const dense = Math.min(3, window.devicePixelRatio || 1);
    for (const canvas of [side.roads, side.over]) canvas.width = canvas.height = Math.round(width * dense);
    const [[left, right], [top, bottom]] = [net.x, net.y].map((all) => [all.reduce((a, b) => Math.min(a, b)) - 1.5, all.reduce((a, b) => Math.max(a, b)) + 1.5]);
    const size = Math.max(right - left, bottom - top);
    side.view = { left: (left + right - size) / 2, top: (top + bottom - size) / 2, scale: width / size, dense };
    drawAll(side);
    drawOver(side);
  }
}

/** A canvas in the coordinates of the town, in blocks. `line` is the width of a small road in pixels. */
function pen(side, canvas) {
  const context = canvas.getContext("2d");
  const { left, top, scale, dense } = side.view;
  context.setTransform(scale * dense, 0, 0, scale * dense, -left * scale * dense, -top * scale * dense);
  context.lineCap = "round";
  return { context, line: Math.min(1.5, Math.max(0.55, scale / 5.5)) / scale };
}

function trace(path, road) {
  const [a, b] = net.roads[road];
  path.moveTo(net.x[a], net.y[a]);
  path.lineTo(net.x[b], net.y[b]);
}

function drawAll(side) {
  const { context, line } = pen(side, side.roads);
  context.fillStyle = colour.ground;
  context.fillRect(-1e3, -1e3, 3e3, 3e3);
  context.fillStyle = colour.water;
  context.beginPath();
  for (const [x, y] of net.river) context.lineTo(x, y);
  context.fill();
  context.strokeStyle = colour.untried;
  for (const main of [0, 1]) {
    const path = new Path2D();
    for (let i = side.done; i < order.length; i++) if (net.main[order[i]] === main) trace(path, order[i]);
    context.lineWidth = line * (main ? 1.7 : 1);
    context.stroke(path);
  }
  paint(side, 0, side.done);
}

/** Draws the roads that have been tried, those that matter more above the others. */
function paint(side, from, to) {
  if (!side.view) return;
  const { context, line } = pen(side, side.roads);
  const paths = new Map();
  const most = Math.log(1 + 60 * net.places);
  for (let i = from; i < to; i++) {
    const cost = effect(side, i);
    const level = cost ? Math.min(LEVELS, 1 + Math.floor((LEVELS * Math.log(1 + cost)) / most)) : 0;
    const key = 2 * level + net.main[order[i]];
    if (!paths.has(key)) paths.set(key, new Path2D());
    trace(paths.get(key), order[i]);
  }
  for (const key of [...paths.keys()].sort((a, b) => a - b)) {
    const level = key >> 1;
    context.strokeStyle = levelColour[level];
    context.lineWidth = line * (1 + 0.5 * (key & 1) + 2.2 * (level / LEVELS) ** 2);
    context.stroke(paths.get(key));
  }
}

/** The station, the closed roads, and what the chosen road is about. */
function drawOver(side) {
  const { context, line } = pen(side, side.over);
  context.clearRect(-1e3, -1e3, 3e3, 3e3);
  const px = 1 / side.view.scale;
  for (const lost of [false, true]) {
    context.fillStyle = lost ? colour.never : colour.later;
    context.beginPath();
    const size = Math.max(0.26, 0.6 * px) * (lost ? 1.25 : 1);
    for (const [place, , then] of side.seen ?? []) {
      if ((then === null) !== lost) continue;
      context.moveTo(net.x[place] + size, net.y[place]);
      context.arc(net.x[place], net.y[place], size, 0, 2 * Math.PI);
    }
    context.fill();
  }
  if (chosen !== null) {
    const path = new Path2D();
    trace(path, chosen);
    for (const [style, width] of [[colour.ground, 9], [colour.never, 6], [colour.later, 3]]) {
      context.strokeStyle = style;
      context.lineWidth = Math.max(width * px, line * width * 0.6);
      context.stroke(path);
    }
  }
  context.lineCap = "butt";
  for (const road of closed) {
    const [a, b] = net.roads[road];
    const [x, y] = [(net.x[a] + net.x[b]) / 2, (net.y[a] + net.y[b]) / 2];
    context.strokeStyle = "#f43f5e";
    context.lineWidth = 2.2 * px;
    context.beginPath();
    for (const sign of [-1, 1]) {
      context.moveTo(x - 5 * px, y - 5 * sign * px);
      context.lineTo(x + 5 * px, y + 5 * sign * px);
    }
    context.stroke();
  }
  const [x, y] = [net.x[net.station], net.y[net.station]];
  for (const [style, radius] of [[colour.ground, 7.5], ["#ffffff", 6], ["#f43f5e", 3.8]]) {
    context.fillStyle = style;
    context.beginPath();
    context.arc(x, y, radius * px, 0, 2 * Math.PI);
    context.fill();
  }
}

// --- the controls -----------------------------------------------------------------------------------------

const tellWorkers = (type) => sides.forEach(({ worker }) => worker.postMessage({ type }));
$("go").onclick = () => {
  const pause = state === "running";
  setState(pause ? "paused" : "running");
  tellWorkers(pause ? "stop" : "go");
};
$("again").onclick = () => begin(net.side, false);
$("browse").oninput = () => choose(order[$("browse").valueAsNumber - 1] ?? null);
$("size").onchange = () => begin(Number($("size").value));
$("close").onclick = () => {
  closed = [...closed, chosen];
  begin();
  $("closed").lastElementChild.querySelector("button").focus();
};
// A page that nobody sees does not need the processor.
document.addEventListener("visibilitychange", () => {
  if (state === "running") tellWorkers(document.hidden ? "stop" : "go");
});
new ResizeObserver(() => net && resize()).observe(document.querySelector(".map"));

for (const [which, source] of [["hand", ByHand], ["chronograph", WithChronograph]]) document.querySelector(`[data-code="${which}"]`).textContent = source.toString();
begin(Number($("size").value));
