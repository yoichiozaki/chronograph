// Chronograph Playground: a versioned-graph editor running the real engine (WebAssembly).
// Everything here talks to the engine through chronograph.js; see docs/wasm.md for the protocol.

import { emptyMarks, FEATURED, graphsIn, lacksAnother, needsAnother, nodeValues, pathEdges, template, valueName, visualize } from "./algorithms.js";
import { ChronographError, load } from "./chronograph.js";
import { ARROW, edgeShape, freeAngle, freePlace, loopShape } from "./drawing.js";
import { changeOf, describeEdit, freeKey, noEdge, replay } from "./staging.js";
import { compareValues, edgeKey, fieldText, formatCell, formatNumber, formatPretty, formatValue, isMap, largestFirst, parseInteger, parseJson, parseWeight, readText, toNumber, truncate } from "./values.js";

const $ = (id) => document.getElementById(id);
const NS = "http://www.w3.org/2000/svg";
const PALETTE = ["#2563eb", "#db2777", "#059669", "#d97706", "#7c3aed", "#0891b2", "#dc2626", "#65a30d", "#9333ea", "#0d9488", "#ea580c", "#4f46e5"];
const LANES = ["var(--lane-0)", "var(--lane-1)", "var(--lane-2)", "var(--lane-3)", "var(--lane-4)", "var(--lane-5)"];

let cg = null;
/** The request to open a file that is being read, if any. A later request takes its place, and
 * once the user goes on with the current graph (`changed`) the file no longer replaces that. */
let opening = null;
/** The fields of the edge form that follow the edge (see liveField). */
const live = {};

const S = {
  commits: new Map(), // version -> record (summary + branch, mergeOf, order)
  byHandle: new Map(), // snapshot handle -> version
  branches: new Map(), // branch name -> head version
  branchOrder: [],
  branch: "main",
  view: null, // { version } or { derived: summary, title }
  compare: null, // version diffed against the viewed one
  pending: [], // the staged edits (see staging.js); a change makes a new list
  positions: new Map(),
  selected: [], // a node, or the two ends of an edge (the same node twice for a loop)
  cursor: null, // the node where the Tab key enters the graph
  marks: emptyMarks(), // of the last run, `by` a query or an algorithm
  answers: {}, // tool -> { version, question, failed }: what its last run was about (see labelAnswer)
  cache: new Map(), // snapshot handle -> content
  diffs: new Map(), // "old->new" -> diff
  derived: new Set(), // handles of operator results not kept as branches
  resultDerived: null, // the operator result the algorithm panel shows (kept until the next run)
  index: null, // the live index: { index, version, branch, kind, source, marks }, marks until they are cleared
  order: 0,
  transform: { x: 0, y: 0, k: 1 }, // the view; if it shows the whole graph, `fits` is the size of the canvas that it does so in
};

// ---------------------------------------------------------------- helpers

function h(tag, props = {}, ...children) {
  const e = document.createElement(tag);
  for (const [k, v] of Object.entries(props)) {
    if (k === "class") e.className = v;
    else if (k.startsWith("on")) e.addEventListener(k.slice(2), v);
    else if (v !== undefined && v !== null && v !== false) e.setAttribute(k, v === true ? "" : v);
  }
  for (const c of children.flat()) if (c !== null && c !== undefined) e.append(c instanceof Node ? c : String(c));
  return e;
}

function svg(tag, attrs = {}, parent) {
  const e = document.createElementNS(NS, tag);
  for (const [k, v] of Object.entries(attrs)) e.setAttribute(k, v);
  if (parent) parent.appendChild(e);
  return e;
}

const fmt = formatNumber;

function describe(e) {
  if (!(e instanceof ChronographError)) return String(e?.message ?? e);
  let text = `${e.name}: ${e.message}`;
  for (const c of e.details.conflicts ?? []) text += `\n  • ${c.message}`;
  return text;
}

function setStatus(text, error = false) {
  const s = $("status");
  s.textContent = text;
  s.className = error ? "error" : "";
}

function showError(box, e, more = "") {
  const el = $(box);
  el.hidden = !e;
  el.textContent = e ? describe(e) + more : "";
}

const field = (form, name) => form.elements.namedItem(name);
/** The string that a field for an ID or a key holds, exactly; the forms never trim or parse it
 * otherwise (see readText). */
const textOf = (form, name, what) => readText(field(form, name).value, what);
/** What the page has written into such fields for the last selection. */
const filled = new Map();
/** Writes a string into such a field so that textOf reads the same one: assigned as it is, the
 * ID "A\nB" would lose its line break and name the node AB. */
function fill(form, name, text) {
  const input = field(form, name);
  input.value = fieldText(text);
  filled.set(input, input.value);
}
/** Empties the fields that still hold what the page has written there. */
function unfill() {
  for (const [input, text] of filled) if (input.value === text) input.value = "";
  filled.clear();
}
const head = (branch = S.branch) => S.commits.get(S.branches.get(branch));
const viewed = () => (S.view?.derived ? S.view.derived : S.commits.get(S.view?.version));
const isHeadView = () => !S.view?.derived && S.view?.version === S.branches.get(S.branch);
/** What is drawn over a version: the marks of the last run if it was on that version, or else those of
 * the live index if it is at that version. */
const marksOn = (version) => [S.marks, S.index?.marks].find((marks) => marks?.version === version) ?? emptyMarks(version);

function remember(summary, extra = {}) {
  const rec = { ...summary, branch: S.branch, mergeOf: null, order: S.order++, ...extra };
  S.commits.set(rec.version, rec);
  S.byHandle.set(rec.snapshot, rec.version);
  return rec;
}

/** The nodes and edges of a version; attribute values with their type (Float64 for 1.0). */
function content(rec) {
  if (!S.cache.has(rec.snapshot)) S.cache.set(rec.snapshot, cg.call("content", { snapshot: rec.snapshot, typed: true }));
  return S.cache.get(rec.snapshot);
}

/** How many edges a version has, in words. A multigraph's summary counts the connected pairs. */
function edgeCount(rec) {
  if (!rec.multigraph) return `${rec.edges} edges`;
  const { length } = content(rec).parallel;
  return `${length} parallel ${length === 1 ? "edge" : "edges"} between ${rec.edges} ${rec.edges === 1 ? "pair" : "pairs"} of nodes`;
}

function jsonInput(text, what) {
  if (!text.trim()) return undefined;
  try {
    return parseJson(text);
  } catch (e) {
    throw new Error(`${what} is not valid JSON: ${e.message}`);
  }
}

/** The attributes that a field holds, or undefined if it is empty. */
function attrsInput(text) {
  const attrs = jsonInput(text, "Attributes");
  if (attrs !== undefined && !isMap(attrs)) throw new Error(`Attributes must be a JSON object, not ${formatValue(attrs)}`);
  return attrs;
}

// ---------------------------------------------------------------- samples

const RAIL = [
  ["Tokyo", "Shinagawa", 7, "Tokaido"], ["Shinagawa", "Shin-Yokohama", 11, "Tokaido"], ["Shin-Yokohama", "Odawara", 16, "Tokaido"],
  ["Odawara", "Atami", 9, "Tokaido"], ["Atami", "Mishima", 8, "Tokaido"], ["Mishima", "Shizuoka", 19, "Tokaido"],
  ["Shizuoka", "Hamamatsu", 23, "Tokaido"], ["Hamamatsu", "Toyohashi", 11, "Tokaido"], ["Toyohashi", "Nagoya", 19, "Tokaido"],
  ["Nagoya", "Kyoto", 35, "Tokaido"], ["Nagoya", "Gifu-Hashima", 11, "Tokaido local"], ["Gifu-Hashima", "Maibara", 15, "Tokaido local"],
  ["Maibara", "Kyoto", 20, "Tokaido local"], ["Kyoto", "Shin-Osaka", 14, "Tokaido"], ["Shin-Osaka", "Shin-Kobe", 13, "Sanyo"],
  ["Shin-Kobe", "Okayama", 32, "Sanyo"], ["Okayama", "Hiroshima", 36, "Sanyo"], ["Hiroshima", "Kokura", 44, "Sanyo"],
  ["Kokura", "Hakata", 17, "Sanyo"], ["Tokyo", "Omiya", 24, "Tohoku"], ["Omiya", "Sendai", 65, "Tohoku"],
  ["Omiya", "Takasaki", 26, "Joetsu"], ["Takasaki", "Karuizawa", 16, "Hokuriku"], ["Karuizawa", "Nagano", 19, "Hokuriku"],
  ["Nagano", "Toyama", 48, "Hokuriku"], ["Toyama", "Kanazawa", 22, "Hokuriku"],
];
const HUBS = new Set(["Tokyo", "Nagoya", "Shin-Osaka", "Hakata", "Omiya", "Kyoto"]);

const SUPPLY = [
  ["Mine-North", "Smelter", 9], ["Mine-South", "Smelter", 7], ["Port", "Smelter", 5], ["Smelter", "Mill", 12],
  ["Port", "Mill", 4], ["Mill", "Factory-A", 8], ["Mill", "Factory-B", 7], ["Smelter", "Factory-B", 3],
  ["Factory-A", "Hub-East", 6], ["Factory-A", "Hub-West", 4], ["Factory-B", "Hub-West", 8], ["Hub-East", "Store-1", 5],
  ["Hub-East", "Store-2", 4], ["Hub-West", "Store-3", 6], ["Hub-West", "Store-4", 5], ["Hub-East", "Store-3", 2],
];

// From, to, key, minutes; the numbers are invented.
const SERVICES = [
  ["Tokyo", "Osaka", "rail", 150, { fare: 140 }], ["Tokyo", "Osaka", "air", 70, { fare: 200 }], ["Tokyo", "Osaka", "night bus", 480, { fare: 60 }],
  ["Osaka", "Fukuoka", "rail", 150, { fare: 150 }], ["Osaka", "Fukuoka", "air", 80, { fare: 180 }], ["Osaka", "Fukuoka", "ferry", 750, { fare: 80 }],
  ["Tokyo", "Fukuoka", "air", 110, { fare: 300 }], ["Fukuoka", "Tokyo", "air", 100, { fare: 300 }], ["Osaka", "Tokyo", "rail", 150, { fare: 140 }],
];

const nodeEdits = (ids, attrs = () => undefined) => ids.map((id) => ({ op: "add_node", id, attrs: attrs(id) }));

const SAMPLES = {
  rail: {
    title: "Rail network with branches (scenario)",
    build() {
      const stations = [...new Set(RAIL.flatMap(([u, v]) => [u, v]))].filter((s) => s !== "Kanazawa");
      const v1 = remember(cg.create({
        directed: false,
        message: "2024 timetable",
        timestamp: 2024,
        edits: [
          ...nodeEdits(stations, (id) => ({ label: "Station", kind: HUBS.has(id) ? "hub" : "station" })),
          ...RAIL.filter(([, v]) => v !== "Kanazawa").map(([u, v, w, line]) => ({ op: "add_edge", u, v, weight: w, attrs: { type: "SHINKANSEN", line } })),
        ],
      }));
      S.branches.set("main", v1.version);
      const v2 = commitOn("main", [
        { op: "add_node", id: "Kanazawa", attrs: { label: "Station", kind: "station" } },
        { op: "add_edge", u: "Toyama", v: "Kanazawa", weight: 22, attrs: { type: "SHINKANSEN", line: "Hokuriku" } },
      ], "Hokuriku line reaches Kanazawa", 2025);
      branchAt("storm", v1.version);
      commitOn("storm", [{ op: "remove_edge", u: "Atami", v: "Mishima" }], "Typhoon closes Atami–Mishima", 2025);
      branchAt("maglev", v2.version);
      commitOn("maglev", [
        { op: "add_edge", u: "Shinagawa", v: "Nagoya", weight: 40, attrs: { type: "MAGLEV", line: "Chuo" } },
      ], "Chuo maglev Shinagawa–Nagoya (40 min)", 2034);
      commitOn("main", [{ op: "set_weight", u: "Nagoya", v: "Kyoto", weight: 33 }], "Faster Nozomi: Nagoya–Kyoto 33 min", 2026);
      S.branch = "main";
      return "Try: merge the storm and maglev branches into main, scrub the timeline, or run shortest paths from Tokyo.";
    },
  },
  supply: {
    title: "Supply chain with capacities (directed)",
    build() {
      const sites = [...new Set(SUPPLY.flatMap(([u, v]) => [u, v]))];
      const v1 = remember(cg.create({
        directed: true,
        message: "Baseline network",
        edits: [...nodeEdits(sites, (id) => ({ label: id.split("-")[0] })), ...SUPPLY.map(([u, v, w]) => ({ op: "add_edge", u, v, weight: w }))],
      }));
      S.branches.set("main", v1.version);
      commitOn("main", [{ op: "add_edge", u: "Mine-South", v: "Mill", weight: 6 }], "New rail spur Mine-South → Mill");
      return "Try the maximum_flow or minimum_cut algorithm from Mine-North to Store-3, or a topological sort.";
    },
  },
  timetable: {
    title: "Timetable with parallel services (multigraph)",
    build() {
      const v1 = remember(cg.create({
        directed: true,
        multigraph: true,
        message: "Services of a day",
        edits: [
          ...nodeEdits([...new Set(SERVICES.flatMap(([u, v]) => [u, v]))], () => ({ label: "City" })),
          ...SERVICES.map(([u, v, key, weight, attrs]) => ({ op: "add_parallel_edge", u, v, key, weight, attrs })),
        ],
      }));
      S.branches.set("main", v1.version);
      return "Several services connect two cities. Select an edge, then change or remove one of them in the Edit tab.";
    },
  },
  karate: { title: "Zachary's karate club", generator: ["karate_club_graph", { weighted: true }] },
  florentine: { title: "Florentine families", generator: ["florentine_families_graph", {}] },
  scalefree: { title: "Scale-free network (Barabási–Albert, 80 nodes)", generator: ["barabasi_albert_graph", { n: 80, m: 2, seed: 7 }] },
  smallworld: { title: "Small world (Watts–Strogatz, 40 nodes)", generator: ["watts_strogatz_graph", { n: 40, k: 4, p: 0.15, seed: 3 }] },
  grid: { title: "Grid 6 × 8", generator: ["grid_2d_graph", { m: 6, n: 8 }] },
  empty: {
    title: "Empty directed graph",
    build() {
      const v1 = remember(cg.create({ directed: true, message: "empty" }));
      S.branches.set("main", v1.version);
      return "Double-click the canvas to stage nodes, then commit.";
    },
  },
  emptyu: {
    title: "Empty undirected graph",
    build() {
      const v1 = remember(cg.create({ directed: false, message: "empty" }));
      S.branches.set("main", v1.version);
      return "Double-click the canvas to stage nodes, then commit.";
    },
  },
};

function freshState() {
  return {
    commits: new Map(), byHandle: new Map(), branches: new Map(), branchOrder: ["main"], branch: "main", view: null,
    compare: null, pending: [], positions: new Map(), selected: [], cursor: null, marks: emptyMarks(), answers: {}, cache: new Map(),
    diffs: new Map(), derived: new Set(), resultDerived: null, index: null, order: 0,
  };
}

/** Releases every engine handle a session state holds (each once). */
function releaseSession(state) {
  const snapshots = [...new Set([...state.byHandle.keys(), ...state.derived])];
  const indexes = state.index ? [state.index.index] : [];
  if (cg && (snapshots.length || indexes.length)) cg.release(snapshots, indexes);
}

/** Replaces the session with the one `build` creates and displays it. The current session is
 * released only once the new one is on screen; if building or drawing the new one fails, its
 * handles are released, the current session is restored and the error is rethrown. */
function replaceSession(build) {
  opening = null;
  const previous = { ...S };
  Object.assign(S, freshState());
  let result;
  try {
    result = build();
    S.view = { version: S.branches.get(S.branch) };
    relayout(false);
    refreshAll();
  } catch (e) {
    releaseSession(S);
    Object.assign(S, previous);
    refreshAll();
    throw e;
  }
  releaseSession(previous);
  $("index-log").replaceChildren();
  showError("index-error", null);
  renderIndexState();
  for (const tool of ["query", "algorithm"]) forget(tool);
  // What the page has filled in was about the former graph; what the user wrote stays.
  unfill();
  renderEdgeForm();
  if ($("algorithm-args").value === proposed.text) proposeArguments(false);
  return result;
}

function loadSample(key) {
  const sample = SAMPLES[key];
  try {
    const hint = replaceSession(() => {
      if (!sample.generator) return sample.build();
      const [generator, args] = sample.generator;
      const rec = remember({ ...cg.call("generate", { generator, args }), message: sample.title });
      S.branches.set("main", rec.version);
      return "Generated by the library's graph generators. Run an algorithm, or edit and commit.";
    });
    setStatus(`${sample.title} loaded. ${hint}`);
  } catch (e) {
    setStatus(`Cannot load ${sample.title}: ${describe(e)}`, true);
  }
}

/** Notes that the user goes on with the current graph, so that a file still being read must not
 * replace it: whoever stages, unstages, commits, branches, merges or reverts does, also if the engine
 * refuses it, and so does whoever uses one of the forms (see setupForms), also if it cannot be read.
 * Looking around (other versions, queries, algorithms) does not count. */
function touch() {
  if (opening) opening.changed = true;
}

function commitOn(branch, edits, message, timestamp) {
  const parent = S.commits.get(S.branches.get(branch));
  const previous = S.branch;
  S.branch = branch;
  const rec = remember(cg.commit(parent.snapshot, edits, message, timestamp));
  S.branch = previous;
  S.branches.set(branch, rec.version);
  return rec;
}

function branchAt(name, version) {
  S.branches.set(name, version);
  if (!S.branchOrder.includes(name)) S.branchOrder.push(name);
}

// ---------------------------------------------------------------- viewing

/** Releases the derived graphs (operator results) that nothing leads to any more, and forgets their
 * cached content. One is in use as long as it is viewed, the algorithm panel offers it (until the next
 * run), the arguments there name it, or it is kept as a branch. */
function collectDerived() {
  const used = [S.view?.derived?.snapshot, S.resultDerived, ...argumentGraphs()];
  const live = (h) => used.includes(h) || S.byHandle.has(h);
  const drop = [...S.derived].filter((h) => !live(h));
  if (drop.length) cg.release(drop);
  for (const h of drop) S.cache.delete(h);
  S.derived = new Set([...S.derived].filter(live));
}

function viewVersion(version) {
  const { derived, home } = S.view ?? {};
  // A derived graph keeps its places only if this is the branch that starts from it.
  if (home && S.byHandle.get(derived.snapshot) !== version) Object.assign(S, home);
  S.view = { version };
  S.compare = null;
  collectDerived();
  refreshView();
}

/** Shows a derived graph. It has places and a view of its own: `home` is what they were before. */
function viewDerived(summary, title) {
  motion?.finish(); // or the nodes would be left on their way
  const { positions, transform } = S;
  S.view = { derived: summary, title, home: S.view.home ?? { positions, transform } };
  S.positions = new Map(positions);
  S.compare = null;
  collectDerived();
  relayout(false);
  refreshView();
}

/** Draws what is viewed, also if it has nodes that have not been drawn before. A view of the whole
 * graph is one of all that is drawn now, in the canvas as it is now. */
function draw() {
  refit();
  const placed = placeNewNodes(model());
  render();
  reveal(S.transform.fits ? [...elements.nodes.keys()] : placed);
}

function refreshView() {
  const rec = viewed();
  if (!rec) return;
  draw();
  renderTitle();
  renderBanner();
  renderLog();
  renderScrub();
  renderInspector();
  // The staged edits and the edge form are about the head, which may be another one now.
  renderPending();
  renewArguments();
  for (const tool of ["query", "algorithm"]) labelAnswer(tool);
}

function refreshAll() {
  renderBranches();
  refreshView();
}

function renderTitle() {
  const rec = viewed();
  const t = $("view-title");
  t.replaceChildren(
    S.view.derived ? `Derived: ${S.view.title}` : rec.message || "(no message)",
    " ",
    h("span", { class: "meta" }, `${rec.directed ? "directed" : "undirected"}${rec.multigraph ? " multigraph" : ""} · ${rec.nodes} nodes · ${edgeCount(rec)} · v${rec.version}${rec.timestamp !== null && rec.timestamp !== undefined ? ` · t=${rec.timestamp}` : ""}`),
  );
}

function renderBanner() {
  const b = $("banner");
  // Its buttons end what they are about. The title then says where the reader is.
  if (b.contains(document.activeElement)) $("view-title").focus();
  b.replaceChildren();
  b.hidden = true;
  if (S.view.derived) {
    b.hidden = false;
    b.append(
      `Viewing a graph derived by ${S.view.title}; it is a new lineage, not part of the branches.`,
      h("button", { type: "button", onclick: () => viewVersion(S.branches.get(S.branch)) }, "Back to branch head"),
      h("button", { type: "button", onclick: () => newBranch() }, "Start a branch from it"),
    );
  } else if (S.compare) {
    b.hidden = false;
    b.append(`Showing the diff from v${S.compare} to v${S.view.version}: added, removed and changed elements are marked.`,
      h("button", { type: "button", onclick: () => { S.compare = null; refreshView(); } }, "Hide diff"));
  } else if (!isHeadView()) {
    b.hidden = false;
    b.append(
      `Viewing past version v${S.view.version}. New commits go on top of the head of “${S.branch}”.`,
      h("button", { type: "button", onclick: () => viewVersion(S.branches.get(S.branch)) }, "Back to head"),
      h("button", { type: "button", onclick: () => newBranch() }, "Branch from here"),
    );
  }
}

// ---------------------------------------------------------------- history panel

function renderBranches() {
  const names = S.branchOrder.filter((b) => S.branches.has(b));
  $("branch").replaceChildren(...names.map((b) => h("option", { value: b, selected: b === S.branch }, b)));
  const others = names.filter((b) => b !== S.branch);
  const merge = $("merge-from");
  const keep = merge.value;
  merge.replaceChildren(...(others.length ? others.map((b) => h("option", { value: b, selected: b === keep }, b)) : [h("option", { value: "" }, "(no other branch)")]));
  $("merge").disabled = !others.length;
  $("scrub-branch").textContent = S.branch;
}

function laneOf(rec) {
  const i = S.branchOrder.indexOf(rec.branch);
  return i < 0 ? 0 : i;
}

function renderLog() {
  const box = $("graph-log");
  const commits = [...S.commits.values()].filter((c) => !c.hidden).sort((a, b) => b.order - a.order);
  const lanes = Math.max(1, S.branchOrder.length);
  const rowH = 36;
  const x0 = 12;
  const laneW = 14;
  const textX = x0 + lanes * laneW + 6;
  const width = Math.max(180, (box.clientWidth || 240) - 2);
  const chars = Math.max(12, Math.floor((width - textX - 4) / 6.6));
  const clip = (text) => (text.length > chars ? `${text.slice(0, chars - 1)}…` : text);
  // Without a tabindex browsers take the SVG for something to scroll, and stop at it as well.
  const s = svg("svg", { width, height: commits.length * rowH + 8, tabindex: -1, role: "listbox", "aria-label": "Versions, newest first" });
  const row = new Map(commits.map((c, i) => [c.version, i]));
  const cx = (c) => x0 + laneOf(c) * laneW;
  const cy = (c) => row.get(c.version) * rowH + 18;
  const links = svg("g", { "aria-hidden": "true" }, s);
  for (const c of commits) {
    for (const [target, dashed] of [[c.parent, false], [c.mergeOf, true]]) {
      const p = target && S.commits.get(target);
      if (!p || !row.has(p.version)) continue;
      const d = `M${cx(c)},${cy(c)} C${cx(c)},${cy(c) + rowH * 0.6} ${cx(p)},${cy(p) - rowH * 0.6} ${cx(p)},${cy(p)}`;
      svg("path", { d, fill: "none", stroke: LANES[laneOf(dashed ? p : c) % LANES.length], "stroke-width": 2, "stroke-dasharray": dashed ? "4 3" : "" }, links);
    }
  }
  const heads = new Map();
  for (const [b, v] of S.branches) heads.set(v, [...(heads.get(v) ?? []), b]);
  const isViewed = (c) => !S.view.derived && S.view.version === c.version;
  const stop = commits.find(isViewed) ?? commits[0];
  // Drawing anew must not take the focus from the row that has it.
  const focused = box.contains(document.activeElement) ? document.activeElement.dataset.version : undefined;
  for (const c of commits) {
    const g = svg("g", { class: `commit${isViewed(c) ? " viewed" : ""}`, role: "option", "aria-selected": String(isViewed(c)), tabindex: c === stop ? 0 : -1, "data-version": c.version }, s);
    svg("rect", { class: "hit", x: 0, y: cy(c) - rowH / 2, width, height: rowH, fill: "transparent" }, g);
    svg("circle", { cx: cx(c), cy: cy(c), r: 5, fill: LANES[laneOf(c) % LANES.length], stroke: "var(--panel)", "stroke-width": 2 }, g);
    const label = svg("text", { x: textX, y: cy(c) - 2 }, g);
    label.textContent = clip(c.message || "(no message)");
    const names = heads.get(c.version);
    const meta = svg("text", { class: "meta", x: textX, y: cy(c) + 11 }, g);
    // The name of a branch comes first: the rest is also in the title of the version.
    const tag = names ? clip(`⟵ ${names.join(", ")}`) : "";
    const facts = [`v${c.version}`, ...(c.timestamp !== null && c.timestamp !== undefined ? [`t=${c.timestamp}`] : []), `${c.nodes}n ${c.edges}${c.multigraph ? " pairs" : "e"}`];
    while (facts.length > 1 && facts.join(" · ").length + tag.length + 1 > chars) facts.pop();
    meta.textContent = clip(facts.join(" · "));
    if (tag) svg("tspan", { class: "head-label", dx: 6, fill: LANES[laneOf(c) % LANES.length] }, meta).textContent = tag;
    const title = svg("title", {}, g);
    title.textContent = `${c.message}\nversion ${c.version}${c.parent ? `, parent ${c.parent}` : " (root)"}\ndigest ${c.digest.slice(0, 16)}…`;
    g.setAttribute("aria-label", [
      c.message || "(no message)",
      ...(names ?? []).map((name) => `head of ${name}`),
      `version ${c.version}`,
      ...(c.timestamp !== null && c.timestamp !== undefined ? [`time ${c.timestamp}`] : []),
      `${c.nodes} nodes`,
      c.multigraph ? `${c.edges} connected pairs` : `${c.edges} edges`,
    ].join(", "));
    g.addEventListener("click", () => viewVersion(c.version));
  }
  box.replaceChildren(s);
  if (focused !== undefined) focusVersion(focused);
}

/** Puts the focus on the row of a version. */
function focusVersion(version) {
  const row = $("graph-log").querySelector(`[data-version="${version}"]`);
  row?.focus();
  row?.scrollIntoView({ block: "nearest" });
}

/** The versions of every branch from the keyboard: the arrow keys, Home and End show the next one.
 * No branch is checked out for it. */
function setupLog() {
  $("graph-log").addEventListener("keydown", (event) => {
    const rows = [...$("graph-log").querySelectorAll(".commit")];
    const i = rows.indexOf(event.target);
    if (i < 0) return;
    const to = { ArrowDown: i + 1, ArrowUp: i - 1, Home: 0, End: rows.length - 1, Enter: i, " ": i }[event.key];
    if (to === undefined) return;
    event.preventDefault();
    const { version } = rows[Math.max(0, Math.min(rows.length - 1, to))].dataset;
    if (S.view.derived || version !== S.view.version) viewVersion(version);
    focusVersion(version);
  });
}

let scrubHistory = [];
function renderScrub() {
  const rec = head();
  if (!rec) return;
  scrubHistory = cg.history(rec.snapshot);
  const scrub = $("scrub");
  scrub.max = String(scrubHistory.length - 1);
  const at = scrubHistory.findIndex((e) => !S.view.derived && e.version === S.view.version);
  scrub.value = String(at < 0 ? scrubHistory.length - 1 : at);
  scrub.disabled = scrubHistory.length < 2;
  const e = scrubHistory[Number(scrub.value)];
  $("scrub-label").textContent = e ? `${Number(scrub.value) + 1}/${scrubHistory.length}: ${e.message || "(no message)"}${e.timestamp !== null ? ` (t=${e.timestamp})` : ""}` : "";
  scrub.setAttribute("aria-valuetext", $("scrub-label").textContent);
}

function ensureVersion(version) {
  if (S.commits.has(version)) return version;
  const summary = cg.call("ancestor", { snapshot: head().snapshot, version });
  remember(summary, { hidden: true });
  return version;
}

// ---------------------------------------------------------------- branches, merges

/** Makes a branch the one that commits go to, and shows its head. */
function checkout(name) {
  S.branch = name;
  showError("index-error", null); // that was about the head of another branch
  viewVersion(S.branches.get(name));
  renderBranches();
}

/** Creates a branch at the viewed graph and checks it out; both the branch form and the banner
 * buttons come here. A derived graph (an operator result) starts a new lineage, so it is first
 * remembered as the branch's root commit. */
function newBranch() {
  touch();
  const input = field($("form-branch"), "name");
  const name = input.value.trim() || `branch-${S.branchOrder.length}`;
  if (S.branches.has(name)) return setStatus(`A branch named “${name}” already exists.`, true);
  let version = S.view?.version;
  const derived = S.view?.derived;
  if (derived) {
    const known = S.byHandle.get(derived.snapshot);
    if (known) {
      version = known;
    } else {
      const prev = S.branch;
      S.branch = name;
      version = remember(derived, { message: `${S.view.title} (derived)` }).version;
      S.branch = prev;
    }
  }
  if (!S.commits.has(version)) return setStatus("There is no viewed version to branch from.", true);
  branchAt(name, version);
  input.value = "";
  checkout(name);
  setStatus(`Created and checked out branch “${name}”. Commits now go on top of it.${misfits()}`);
}

function mergeBranch() {
  const other = $("merge-from").value;
  if (!other || !S.branches.has(other)) return setStatus("Create another branch first.", true);
  touch();
  const ours = head();
  const theirs = head(other);
  try {
    const rec = remember(cg.merge(ours.snapshot, theirs.snapshot, `Merge ${other} into ${S.branch}`), { mergeOf: theirs.version });
    S.branches.set(S.branch, rec.version);
    const note = advanceIndex(rec);
    viewVersion(rec.version);
    setStatus(`Merged “${other}” into “${S.branch}” (three-way merge).${note}${misfits()}`);
  } catch (e) {
    setStatus(describe(e), true);
  }
}

function revertViewed() {
  if (S.view.derived) return;
  touch();
  try {
    const rec = remember(cg.call("revert", { snapshot: head().snapshot, version: S.view.version, message: `Revert “${S.commits.get(S.view.version).message}”` }));
    S.branches.set(S.branch, rec.version);
    const note = advanceIndex(rec);
    viewVersion(rec.version);
    setStatus(`Reverted: a new commit applies the inverse of that commit's own changes.${note}${misfits()}`);
  } catch (e) {
    setStatus(describe(e), true);
  }
}

function compareWithHead() {
  if (S.view.derived) return;
  const from = S.view.version;
  const to = S.branches.get(S.branch);
  if (from === to) return setStatus("Select an older version first; the diff goes from it to the head.", true);
  // Compute the comparison before changing the view, so that a failure leaves the view as it was.
  const [old, current] = [S.commits.get(from), S.commits.get(to)];
  let changes;
  let byContent = false;
  try {
    changes = cg.diff(old.snapshot, current.snapshot);
  } catch (e) {
    if (!(e instanceof ChronographError && e.name === "LineageError")) return setStatus(`Cannot compare: ${describe(e)}`, true);
    // Unrelated lineages (a branch started from a derived graph): compare the contents instead.
    try {
      changes = cg.call("diff_by_content", { old: old.snapshot, new: current.snapshot });
      byContent = true;
    } catch (inner) {
      return setStatus(`These versions belong to unrelated lineages and cannot be compared by content either: ${describe(inner)}`, true);
    }
  }
  S.diffs.set(`${from}->${to}`, changes);
  S.view = { version: to };
  S.compare = from;
  refreshView();
  setStatus(byContent
    ? `v${from} and v${to} belong to unrelated lineages, so the diff compares their contents.`
    : `Showing the changes from v${from} to v${to}.`);
}

// ---------------------------------------------------------------- staging and committing

/** The staged edits applied to the head of the branch (see replay), anew whenever one of them
 * changes. */
let replayed = null;
function staged() {
  const rec = head();
  if (replayed?.rec !== rec || replayed.pending !== S.pending) replayed = { rec, pending: S.pending, ...replay(rec, content(rec), S.pending) };
  return replayed;
}

/** Stages an edit. One that cannot be applied after those before it is an error. */
function stage(edit) {
  touch();
  const pending = [...S.pending, edit];
  const { problem } = replay(head(), content(head()), pending).steps.at(-1);
  if (problem) throw new Error(problem);
  setPending(pending);
}

/** Puts a longer or a shorter list of staged edits in the place of the present one. */
function setPending(pending) {
  if (pending.length === S.pending.length) return; // there was nothing to discard
  touch();
  const before = staged().nodes;
  S.pending = pending;
  const after = staged().nodes;
  forgetPlaces([...before.keys()].filter((id) => !after.has(id)));
  renderPending();
  const drawn = elements.nodes;
  draw();
  // The user looks for what has come, also if an older version has a place for it.
  reveal([...elements.nodes.keys()].filter((id) => !drawn.has(id)));
}

function unstage(edit) {
  setPending(S.pending.filter((e) => e !== edit));
  if (misfits()) setStatus(misfits().trim(), true);
}

/** What the status line adds when edits that are still staged have lost what they are about. */
function misfits() {
  const n = staged().steps.filter((s) => s.problem).length;
  return n ? ` ${n} staged ${n === 1 ? "edit" : "edits"} cannot be applied any more: see the list.` : "";
}

function renderPending() {
  const list = $("pending");
  const at = [...list.querySelectorAll("button")].indexOf(document.activeElement);
  const { steps } = staged();
  list.replaceChildren(...S.pending.map((e, i) => h("li", { class: steps[i].problem ? "failed" : "" }, describeEdit(e),
    h("button", { type: "button", title: "Unstage", "aria-label": `Unstage ${describeEdit(e)}`, onclick: () => unstage(e) }, "✕"),
    steps[i].problem ? h("div", { class: "why" }, steps[i].problem) : null)));
  $("pending-count").textContent = String(S.pending.length);
  renderEdgeForm();
  // After the last edit is unstaged, the field below is the next thing to use.
  if (at >= 0) (list.querySelectorAll("button")[Math.min(at, S.pending.length - 1)] ?? field($("form-commit"), "message")).focus();
}

/** A field of the edge form for something that the edge has. It shows what that is at the moment
 * until the user writes something else. While the form names no edge, it has what the user wrote
 * last. */
function liveField(input) {
  let own = input.value;
  let written = false;
  input.addEventListener("input", () => {
    own = input.value;
    written = true;
  });
  return {
    show(text) {
      if (!written) input.value = text ?? own;
    },
    /** What was written is staged now, or was meant for another edge. */
    release(text = own) {
      own = text;
      written = false;
    },
  };
}

/** Shows what the names in the edge form stand for on the head with the staged edits: the weight and
 * the attributes of the edge, and in a multigraph all parallel edges between the two nodes. */
function renderEdgeForm() {
  const form = $("form-edge");
  const multi = Boolean(head()?.multigraph);
  for (const part of document.querySelectorAll("[data-graph]")) part.hidden = !multi;
  field(form, "set").textContent = multi ? "Set" : "Set weight";
  const [u, v, key] = ["u", "v", "key"].map((name) => {
    try {
      return field(form, name).value === "" ? undefined : textOf(form, name);
    } catch {
      return undefined; // half a JSON string: still being typed, and the name of nothing
    }
  });
  const edges = u === undefined || v === undefined ? new Map() : staged().edges(u, v);
  const edge = edges.get(multi ? key : undefined);
  live.weight.show(edge && String(edge.weight));
  live.attrs.show(edge && formatValue(edge.attrs));
  $("parallel").replaceChildren(...(multi ? [...edges] : []).map(([key, { weight, attrs }]) =>
    h("li", {}, h("button", { type: "button", onclick: () => pickEdge(key) }, fieldText(key)), ` ${weight} ${formatValue(attrs)}`)));
}

/** Shows the edge that the form names as it is, instead of what was written into the form. */
function resetEdgeForm(attrs) {
  live.weight.release();
  live.attrs.release(attrs);
  renderEdgeForm();
}

/** Names a parallel edge from the list in both forms that change edges. */
function pickEdge(key) {
  const [edge, attr] = [$("form-edge"), $("form-attr")];
  fill(edge, "key", key);
  fill(attr, "parallel", key);
  for (const name of ["u", "v"]) fill(attr, name, textOf(edge, name));
  setAttrKind("edge");
  resetEdgeForm();
  field(edge, "weight").focus();
}

function commitPending(message, timestamp) {
  touch();
  const { steps } = staged();
  let rec;
  try {
    const { problem } = steps.find((s) => s.problem) ?? {};
    if (problem) throw new Error(problem);
    rec = remember(cg.commit(head().snapshot, steps.map((s) => s.edit), message, timestamp));
  } catch (e) {
    // The engine names the edit that it refuses. It would do so again until the list or the head changes.
    const step = e instanceof ChronographError ? steps[e.details.index] : undefined;
    if (step) step.problem = describe(e);
    renderPending();
    setStatus(`Nothing was committed. ${describe(e)}`, true);
    return false;
  }
  S.branches.set(S.branch, rec.version);
  S.pending = [];
  // The commit exists from here on: a failure below is a display problem, not a lost commit.
  try {
    renderPending();
    const note = advanceIndex(rec);
    viewVersion(rec.version);
    setStatus(`Committed v${rec.version} on “${S.branch}”: ${rec.nodes} nodes, ${edgeCount(rec)}.${note}`);
  } catch (e) {
    setStatus(`Committed v${rec.version} on “${S.branch}”, but it could not be displayed: ${describe(e)}`, true);
  }
  return true;
}

function nextNodeId() {
  const taken = new Set(content(viewed()).nodes.map((n) => n.id));
  for (const e of S.pending) if (e.op === "add_node") taken.add(e.id);
  for (let i = 1; ; i++) if (!taken.has(`n${i}`)) return `n${i}`;
}

// ---------------------------------------------------------------- layout and rendering

function centroid(ids) {
  let x = 0;
  let y = 0;
  let n = 0;
  for (const id of ids) {
    const p = S.positions.get(id);
    if (p) { x += p.x; y += p.y; n++; }
  }
  return n ? { x: x / n, y: y / n } : null;
}

/** Gives nodes that are drawn for the first time a free place among their neighbours, or without any
 * in the middle of what the user sees. Returns their IDs. */
function placeNewNodes({ nodes, edges }) {
  const neighbors = new Map([...nodes.keys()].filter((id) => !S.positions.has(id)).map((id) => [id, []]));
  if (neighbors.size === 0) return [];
  for (const { u, v } of edges.values()) {
    neighbors.get(u)?.push(v);
    neighbors.get(v)?.push(u);
  }
  const { x, y, k } = S.transform;
  const { clientWidth, clientHeight } = $("canvas");
  const middle = { x: (clientWidth / 2 - x) / k, y: (clientHeight / 2 - y) / k };
  for (const [id, others] of neighbors) S.positions.set(id, freePlace(centroid(others) ?? middle, [...S.positions.values()]));
  return [...neighbors.keys()];
}

/** Forgets where these nodes were, which are staged no longer. The next one with such an ID is a new
 * node, unless there is a version that has one, or the graph on display does. */
function forgetPlaces(ids) {
  const heads = [...S.branches.values()].map((version) => S.commits.get(version).snapshot);
  const known = (id, snapshots) => snapshots.some((snapshot) => cg.call("node_history", { snapshot, id }).length > 0);
  for (const id of ids) {
    if (!known(id, [...heads, viewed().snapshot])) S.positions.delete(id);
    if (!known(id, heads)) S.view.home?.positions.delete(id);
  }
}

/** Shows the whole graph if one of these nodes is drawn outside the canvas. */
function reveal(ids) {
  const { x, y, k } = S.transform;
  const { clientWidth, clientHeight } = $("canvas");
  const outside = (at, size) => at < 15 || at > size - 15;
  const hidden = ids.filter((id) => elements.nodes.has(id)).map((id) => S.positions.get(id));
  if (hidden.some((p) => outside(p.x * k + x, clientWidth) || outside(p.y * k + y, clientHeight))) fit();
}

function relayout(animate = true) {
  const rec = viewed();
  if (!rec) return;
  if (rec.nodes === 0) {
    // Nothing to lay out, but the view may be that of another graph.
    fit();
    return;
  }
  if (S.marks.layout) S.marks = emptyMarks(S.marks.version); // the canvas has another layout now
  let layout;
  try {
    layout = cg.run(rec.snapshot, rec.nodes <= 60 ? "kamada_kawai_layout" : "spring_layout", rec.nodes <= 60 ? { weighted: false } : { seed: 1, iterations: 120 });
  } catch {
    layout = cg.run(rec.snapshot, "circular_layout");
  }
  applyLayout(layout, animate);
}

let motion = null; // the layout that is being applied; `moved` if the user has moved the view since

/** Moves the nodes to the places of a layout and shows the whole graph. What the user does meanwhile
 * comes later, so a node that is dragged stays there, and so does a view that is moved or zoomed. */
function applyLayout(pairs, animate = true) {
  motion = null;
  const scale = 300 * Math.max(1, Math.sqrt(pairs.length / 30));
  const target = new Map(pairs.map(([id, [x, y]]) => [id, { x: x * scale, y: y * scale }]));
  if (!animate) {
    for (const [id, p] of target) S.positions.set(id, p);
    fit();
    return;
  }
  const { positions } = S;
  const start = new Map(positions);
  const last = new Map(positions); // where the steps have put the nodes
  const t0 = performance.now();
  const mine = { moved: false, finish: () => step(Infinity) };
  motion = mine;
  const step = (now) => {
    if (motion !== mine || S.positions !== positions) return; // another layout or another graph has come
    const t = Math.min(1, (now - t0) / 500);
    const ease = t * (2 - t);
    for (const [id, p] of target) {
      if (positions.get(id) !== last.get(id)) continue;
      const s = start.get(id) ?? p;
      const place = { x: s.x + (p.x - s.x) * ease, y: s.y + (p.y - s.y) * ease };
      positions.set(id, place);
      last.set(id, place);
    }
    render();
    if (t < 1) return requestAnimationFrame(step);
    if (!mine.moved) fit();
    motion = null;
  };
  requestAnimationFrame(step);
}

function model() {
  const rec = viewed();
  const data = content(rec);
  const directed = rec.directed;
  const nodes = new Map(data.nodes.map((n) => [n.id, { id: n.id, attrs: n.attrs, state: "" }]));
  const edges = new Map(data.edges.map((e) => [edgeKey(e.u, e.v, directed), { ...e, state: "", label: String(e.weight) }]));
  // A multigraph is drawn as the algorithms see it: one edge per pair, with the smallest weight.
  // Its attributes are the parallel edges by key.
  const least = (weight, count) => (count > 1 ? `${weight} (least of ${count})` : String(weight));
  if (rec.multigraph) for (const e of edges.values()) e.label = least(e.weight, Object.keys(e.attrs).length);
  // The comparison was computed (and checked) by compareWithHead; drawing never calls the engine
  // for it, so a redraw cannot fail on it.
  const d = S.compare ? S.diffs.get(`${S.compare}->${rec.version}`) : undefined;
  if (d) {
    for (const id of d.added_nodes) if (nodes.has(id)) nodes.get(id).state = "added";
    for (const id of d.removed_nodes) nodes.set(id, { id, attrs: {}, state: "removed" });
    for (const [u, v, w] of d.added_edges) { const e = edges.get(edgeKey(u, v, directed)); if (e) e.state = "added"; }
    for (const [u, v, w] of d.removed_edges) edges.set(edgeKey(u, v, directed), { u, v, weight: w, attrs: {}, state: "removed", label: String(w) });
    for (const [u, v, a, b] of d.weight_changes) { const e = edges.get(edgeKey(u, v, directed)); if (e) { e.state = "changed"; e.label = `${a}→${b}`; } }
    for (const [id] of d.node_attr_changes) { const n = nodes.get(id); if (n && !n.state) n.state = "changed"; }
    for (const [u, v] of d.edge_attr_changes) { const e = edges.get(edgeKey(u, v, directed)); if (e && !e.state) e.state = "changed"; }
  }
  if (isHeadView()) {
    const { nodes: added, pairs } = staged();
    for (const [id, attrs] of added) if (!nodes.has(id)) nodes.set(id, { id, attrs, state: "staged" });
    for (const [key, { u, v, edges: between }] of pairs) {
      if (edges.has(key) || between.size === 0 || !nodes.has(u) || !nodes.has(v)) continue;
      const [weight] = [...between.values()].map((e) => e.weight).sort(compareValues);
      edges.set(key, { u, v, weight, attrs: {}, state: "staged", label: least(weight, between.size) });
    }
  }
  return { directed, nodes, edges };
}

function colorRamp(t) {
  const a = [148, 163, 184];
  const b = [37, 99, 235];
  const c = [219, 39, 119];
  const [p, q, s] = t < 0.5 ? [a, b, t * 2] : [b, c, (t - 0.5) * 2];
  return `rgb(${p.map((x, i) => Math.round(x + (q[i] - x) * s)).join(",")})`;
}

let elements = { nodes: new Map(), edges: [] };

function render() {
  const canvas = $("canvas");
  const rec = viewed();
  if (!rec) return;
  const m = model();
  const marks = marksOn(rec.version);
  const values = marks.values;
  // Exact extremes for the legend; approximate numbers only place values on the color and radius
  // scale (distinct 64-bit values may share a color, never a label).
  let least;
  let most;
  if (values) {
    for (const v of values.values()) {
      if (!Number.isFinite(toNumber(v))) continue;
      if (least === undefined || compareValues(v, least) < 0) least = v;
      if (most === undefined || compareValues(v, most) > 0) most = v;
    }
  }
  const [lo, hi] = least === undefined ? [0, 0] : [toNumber(least), toNumber(most)];
  const norm = (value) => {
    const v = toNumber(value);
    return Number.isFinite(v) && hi > lo ? (v - lo) / (hi - lo) : Number.isFinite(v) ? 0.5 : 0;
  };
  const groupOf = new Map();
  if (marks.groups) marks.groups.forEach((g, i) => g.forEach((id) => groupOf.set(id, i)));
  const onPath = pathEdges(marks.path, m.directed);
  const radius = (id) => (values && values.has(id) ? 5 + 9 * Math.sqrt(norm(values.get(id))) : 8);
  if (!m.nodes.has(S.cursor)) S.cursor = S.selected.find((id) => m.nodes.has(id)) ?? m.nodes.keys().next().value ?? null;
  // Drawing anew must not take the focus from the node that has it.
  const focused = canvas.contains(document.activeElement);

  canvas.replaceChildren();
  const defs = svg("defs", {}, canvas);
  const { size, inside } = ARROW;
  const marker = svg("marker", { id: "arrow", refX: inside, refY: size / 2, markerWidth: size, markerHeight: size, markerUnits: "userSpaceOnUse", orient: "auto-start-reverse" }, defs);
  svg("path", { d: `M0,0 L${size},${size / 2} L0,${size} z` }, marker);
  const { x, y, k } = S.transform;
  const world = svg("g", { id: "world", role: "presentation", transform: `translate(${x},${y}) scale(${k})` }, canvas);
  // The edges have no names here: selecting a node lists them in the inspector.
  const edgeLayer = svg("g", { "aria-hidden": "true" }, world);
  const nodeLayer = svg("g", { role: "presentation" }, world);
  elements = { nodes: new Map(), edges: [] };
  const showWeights = $("show-weights").checked;
  const showLabels = $("show-labels").checked;
  const [s0, s1] = S.selected;
  const selectedEdge = s1 === undefined ? null : edgeKey(s0, s1, m.directed);
  // The other ends of the edges at every node with a loop, to draw the loop between them.
  const around = new Map([...m.edges.values()].filter((e) => e.u === e.v).map((e) => [e.u, []]));
  for (const { u, v } of around.size ? m.edges.values() : []) {
    around.get(u)?.push(v);
    around.get(v)?.push(u);
  }

  for (const [key, e] of m.edges) {
    const classes = ["edge"];
    if (e.state) classes.push(e.state);
    if (onPath.has(key)) classes.push("path");
    if (marks.edges.has(key) || marks.links.has(key)) classes.push("marked");
    if (key === selectedEdge) classes.push("selected");
    const g = svg("g", { class: classes.join(" "), "data-edge": key }, edgeLayer);
    const group = marks.edgeGroups.get(key);
    if (group !== undefined) g.style.setProperty("--mark", PALETTE[group % PALETTE.length]);
    const line = svg("path", { class: "line" }, g);
    // Without a direction of its own an edge shows which way something flows along it.
    const ends = m.directed ? { end: true } : { start: marks.arrows.has(edgeKey(e.v, e.u, true)), end: marks.arrows.has(edgeKey(e.u, e.v, true)) };
    for (const [end, arrow] of Object.entries(ends)) if (arrow) line.setAttribute(`marker-${end}`, "url(#arrow)");
    if (e.state === "staged") line.setAttribute("stroke-dasharray", "5 4");
    // A line is too thin to point at.
    const hit = svg("path", { class: "hit" }, g);
    const extra = marks.edgeLabels.get(key) ?? marks.links.get(key);
    const text = showWeights || extra ? svg("text", {}, g) : null;
    if (text) text.textContent = extra ? `${e.label} · ${extra}` : e.label;
    const title = svg("title", {}, g);
    title.textContent = `${fieldText(e.u)} ${m.directed ? "→" : "–"} ${fieldText(e.v)}: ${e.label}${Object.keys(e.attrs ?? {}).length ? `\n${formatValue(e.attrs)}` : ""}`;
    const twin = m.directed && e.u !== e.v && m.edges.has(edgeKey(e.v, e.u, true));
    elements.edges.push({ e, lines: [line, hit], text, ends, twin, around: e.u === e.v ? around.get(e.u) : null });
  }
  const links = [...marks.links].map(([key, label]) => [...JSON.parse(key), key, label]).filter(([u, v, key]) => !m.edges.has(key) && u !== v && m.nodes.has(u) && m.nodes.has(v));
  for (const [u, v, key, label] of links) {
    const g = svg("g", { class: "link", "data-link": key }, edgeLayer);
    const line = svg("path", { class: "line" }, g);
    if (m.directed) line.setAttribute("marker-end", "url(#arrow)");
    const text = label ? svg("text", {}, g) : null;
    if (text) text.textContent = label;
    // It bends like one of two opposite edges, or it would run along the edges and nodes between its ends.
    elements.edges.push({ e: { u, v }, lines: [line], text, ends: { end: m.directed }, twin: true, around: null });
  }
  for (const n of m.nodes.values()) {
    const classes = ["node"];
    if (n.state) classes.push(n.state);
    if (marks.nodes.has(n.id)) classes.push("marked");
    if (marks.path.includes(n.id)) classes.push("path");
    if (S.selected.includes(n.id)) classes.push("selected");
    const said = [fieldText(n.id)];
    if (values && values.has(n.id)) said.push(fmt(values.get(n.id)));
    if (groupOf.has(n.id)) said.push(`group ${groupOf.get(n.id) + 1}`);
    said.push(...classes.filter((c) => !["node", "selected"].includes(c)));
    const g = svg("g", { class: classes.join(" "), "data-id": n.id, role: "option", "aria-selected": String(S.selected.includes(n.id)), "aria-label": said.join(", "), tabindex: n.id === S.cursor ? 0 : -1 }, nodeLayer);
    const r = radius(n.id);
    svg("circle", { class: "focus-ring", r: r + 7 }, g);
    const c = svg("circle", { class: "dot", r }, g);
    if (values && values.has(n.id)) c.style.fill = colorRamp(norm(values.get(n.id)));
    else if (groupOf.has(n.id)) c.style.fill = PALETTE[groupOf.get(n.id) % PALETTE.length];
    if (showLabels) {
      const t = svg("text", { x: r + 3, y: 4 }, g);
      t.textContent = fieldText(n.id);
    }
    if (values && values.has(n.id)) {
      const t = svg("text", { class: "value", x: r + 3, y: 15 }, g);
      t.textContent = fmt(values.get(n.id));
    }
    const title = svg("title", {}, g);
    title.textContent = `${fieldText(n.id)}${Object.keys(n.attrs ?? {}).length ? `\n${formatValue(n.attrs)}` : ""}`;
    elements.nodes.set(n.id, { g, r });
  }
  updatePositions();
  if (focused) elements.nodes.get(S.cursor)?.g.focus({ preventScroll: true });
  renderLegend(marks, least, most, links.length > 0);
}

function updatePositions() {
  const place = (id) => ({ x: 0, y: 0, ...S.positions.get(id), r: elements.nodes.get(id)?.r ?? 9 });
  for (const [id, { g }] of elements.nodes) {
    const p = place(id);
    g.setAttribute("transform", `translate(${p.x},${p.y})`);
  }
  for (const { e, lines, text, ends, twin, around } of elements.edges) {
    const a = place(e.u);
    const { d, label } = around ? loopShape(a, freeAngle(a, around.map(place)), ends) : edgeShape(a, place(e.v), { ...ends, twin });
    for (const line of lines) line.setAttribute("d", d);
    if (text) {
      text.setAttribute("x", label.x);
      text.setAttribute("y", label.y);
      text.setAttribute("text-anchor", label.anchor);
    }
  }
}

function renderLegend(marks, least, most, dotted) {
  const box = $("legend");
  const items = [];
  if (S.compare) {
    items.push(h("span", {}, h("i", { style: "background:var(--added)" }), "added"), h("span", {}, h("i", { style: "background:var(--removed)" }), "removed"), h("span", {}, h("i", { style: "background:var(--changed)" }), "changed"));
  }
  if (marks.values && least !== undefined) {
    items.push(h("span", {}, `${marks.label}: ${fmt(least)}`, h("span", { class: "ramp", style: `background:linear-gradient(90deg,${colorRamp(0)},${colorRamp(0.5)},${colorRamp(1)})` }), fmt(most)));
  } else if (marks.groups) {
    items.push(h("span", {}, `${marks.label}: ${marks.groups.length} groups`));
  } else if (marks.label) {
    items.push(h("span", {}, marks.label), ...marks.parts.map((part, i) => h("span", {}, h("i", { style: `background:${PALETTE[i % PALETTE.length]}` }), part)));
    if (marks.edgeGroups.size && marks.edgeGroups.size < marks.edges.size) items.push(h("span", {}, h("i", { style: "background:var(--mark)" }), "several"));
  }
  if (dotted) items.push(h("span", {}, h("i", { class: "dotted" }), "no edge of the graph"));
  if (S.pending.length && isHeadView()) items.push(h("span", {}, h("i", { style: "border:2px dashed var(--accent)" }), `${S.pending.length} staged edit(s)`));
  if (!items.length) items.push(h("span", {}, "Marks from queries, algorithms, diffs and indexes appear here."));
  box.replaceChildren(...items);
}

/** The view of the whole graph in the canvas as it is now. */
function wholeView() {
  const canvas = $("canvas");
  const fits = { width: canvas.clientWidth, height: canvas.clientHeight };
  const places = [...model().nodes.keys()].map((id) => S.positions.get(id)).filter(Boolean);
  if (!places.length) return { x: fits.width / 2, y: fits.height / 2, k: 1, fits };
  let minX = Infinity; let minY = Infinity; let maxX = -Infinity; let maxY = -Infinity;
  for (const p of places) {
    minX = Math.min(minX, p.x); minY = Math.min(minY, p.y); maxX = Math.max(maxX, p.x); maxY = Math.max(maxY, p.y);
  }
  const w = fits.width || 800;
  const hgt = fits.height || 600;
  const pad = Math.min(60, w / 4, hgt / 4); // a low canvas needs room for more than the margins
  const k = Math.min(2, Math.min((w - 2 * pad) / Math.max(1, maxX - minX), (hgt - 2 * pad) / Math.max(1, maxY - minY)));
  return { k, x: w / 2 - ((minX + maxX) / 2) * k, y: hgt / 2 - ((minY + maxY) / 2) * k, fits };
}

/** Shows the whole graph. The page keeps it that way (see draw and refit) until the user moves or
 * zooms the view (see moveView). */
function fit() {
  S.transform = wholeView();
  if (motion) motion.moved = false;
  render();
}

/** Shows the whole graph again, if the view did in a canvas that had another size. */
function refit() {
  const { fits } = S.transform;
  const { clientWidth, clientHeight } = $("canvas");
  if (fits && (fits.width !== clientWidth || fits.height !== clientHeight)) fit();
}

/** Moves or zooms the view as the user wants it. From then on it is the user's own. */
function moveView(x, y, k) {
  S.transform = { x, y, k };
  if (motion) motion.moved = true;
  $("world")?.setAttribute("transform", `translate(${x},${y}) scale(${k})`);
}

/** Zooms by `factor` around a point of the canvas, its middle by default. The smallest scale is 0.1, or
 * that of the whole graph if it needs less. */
function zoom(factor, px = $("canvas").clientWidth / 2, py = $("canvas").clientHeight / 2) {
  const { x, y, k } = S.transform;
  let nk = Math.min(6, k * factor);
  if (nk < 0.1) nk = Math.max(nk, Math.min(0.1, k, wholeView().k));
  if (nk !== k) moveView(px - ((px - x) / k) * nk, py - ((py - y) / k) * nk, nk);
}

/** Puts the focus on a node, and the node into view if it is outside the canvas. A view of the whole
 * graph lacks only what was dragged out of it, and shows the whole again. */
function focusNode(id) {
  const p = S.positions.get(id);
  const { x, y, k, fits } = S.transform;
  const { clientWidth: w, clientHeight: hgt } = $("canvas");
  const pad = 30;
  const into = (at, size) => Math.max(pad, Math.min(size - pad, at)) - at;
  const [dx, dy] = [into(p.x * k + x, w), into(p.y * k + y, hgt)];
  if (dx || dy) {
    if (fits) fit();
    else moveView(x + dx, y + dy, k);
  }
  elements.nodes.get(id).g.focus({ preventScroll: true });
}

// ---------------------------------------------------------------- canvas interaction

function worldPoint(event) {
  const rect = $("canvas").getBoundingClientRect();
  const { x, y, k } = S.transform;
  return { x: (event.clientX - rect.left - x) / k, y: (event.clientY - rect.top - y) / k };
}

function setupCanvas() {
  const canvas = $("canvas");
  let drag = null;
  // Pointer capture retargets the following click events to the canvas, so remember what the
  // pointer went down on.
  let downOnElement = false;
  canvas.addEventListener("pointerdown", (event) => {
    const node = event.target.closest?.(".node");
    const edge = event.target.closest?.(".edge");
    downOnElement = Boolean(node ?? edge);
    canvas.setPointerCapture(event.pointerId);
    const start = { x: event.clientX, y: event.clientY };
    if (node) {
      drag = { kind: "node", id: node.dataset.id, start, moved: false, shift: event.shiftKey };
    } else {
      drag = { kind: "pan", edge: edge?.dataset.edge, start, moved: false, origin: S.transform };
      canvas.classList.add("panning");
    }
  });
  canvas.addEventListener("pointermove", (event) => {
    if (!drag) return;
    const dx = event.clientX - drag.start.x;
    const dy = event.clientY - drag.start.y;
    if (Math.hypot(dx, dy) > 4) drag.moved = true;
    if (!drag.moved) return; // a click whose pointer trembles
    if (drag.kind === "pan") moveView(drag.origin.x + dx, drag.origin.y + dy, drag.origin.k);
    else {
      S.positions.set(drag.id, worldPoint(event));
      updatePositions();
    }
  });
  canvas.addEventListener("pointerup", () => {
    canvas.classList.remove("panning");
    if (drag && !drag.moved) {
      if (drag.kind === "node") select(drag.id, drag.shift);
      else if (drag.edge) setSelection(JSON.parse(drag.edge)); // see edgeKey
    }
    drag = null;
  });
  canvas.addEventListener("wheel", (event) => {
    event.preventDefault();
    const rect = canvas.getBoundingClientRect();
    zoom(Math.exp(-event.deltaY * 0.0015), event.clientX - rect.left, event.clientY - rect.top);
  }, { passive: false });
  canvas.addEventListener("dblclick", (event) => {
    if (downOnElement || S.view?.derived) return;
    const at = worldPoint(event);
    // The edit goes on top of the head, so its ID must be free there.
    if (!isHeadView()) viewVersion(S.branches.get(S.branch));
    const id = nextNodeId();
    S.positions.set(id, at);
    stage({ op: "add_node", id });
    setStatus(`Staged node ${id}. Select two nodes (shift-click) to fill in the edge form, then commit.`);
  });
  // The node with the focus is where the Tab key comes back to.
  canvas.addEventListener("focusin", (event) => {
    const id = event.target.dataset?.id;
    if (id === undefined || id === S.cursor) return;
    elements.nodes.get(S.cursor)?.g.setAttribute("tabindex", "-1");
    event.target.setAttribute("tabindex", "0");
    S.cursor = id;
  });
  let typed = { text: "", at: 0 };
  canvas.addEventListener("keydown", (event) => {
    const { id } = event.target.dataset;
    if (id === undefined || event.ctrlKey || event.metaKey || event.altKey) return;
    const ids = [...elements.nodes.keys()];
    const i = ids.indexOf(id);
    const to = { ArrowRight: i + 1, ArrowDown: i + 1, ArrowLeft: i - 1, ArrowUp: i - 1, Home: 0, End: ids.length - 1 }[event.key];
    if (to !== undefined) focusNode(ids[Math.max(0, Math.min(ids.length - 1, to))]);
    else if (event.key === "Enter" || event.key === " ") select(id, event.shiftKey);
    else if (event.key === "Escape") setSelection([]);
    else if (event.key.length === 1) {
      // The first letters of an ID, typed in quick succession; the same letter again goes on.
      const now = performance.now();
      typed = { text: (now - typed.at < 700 ? typed.text : "") + event.key.toLowerCase(), at: now };
      const from = typed.text.length > 1 ? i : i + 1;
      const next = [...ids.slice(from), ...ids.slice(0, from)].find((x) => fieldText(x).toLowerCase().startsWith(typed.text));
      if (next !== undefined) focusNode(next);
    } else return;
    event.preventDefault();
  });
}

/** What a click or Enter on a node does: selects it alone (or nothing, if it was), or with `add` as
 * the second end of an edge, which the first end can be as well. */
function select(id, add) {
  if (add && S.selected.length) setSelection([S.selected[0], id]);
  else setSelection(S.selected.length === 1 && S.selected[0] === id ? [] : [id]);
}

/** Selects no node, one, or the two ends of an edge, and fills them in where the tools take them. */
function setSelection(selected) {
  S.selected = selected;
  const [a, b] = S.selected;
  const node = $("form-node");
  const edge = $("form-edge");
  const attr = $("form-attr");
  if (a !== undefined) {
    unfill(); // one node has no second end, which an edge selected before had
    fill(node, "node", a);
    fill(edge, "u", a);
    fill(attr, "node", a);
    fill(attr, "u", a);
    setAttrKind(b === undefined ? "node" : "edge");
  }
  if (b !== undefined) {
    fill(edge, "v", b);
    fill(attr, "v", b);
  }
  if (a !== undefined) {
    // The key and the attributes in the form were those of another edge.
    field(edge, "key").value = "";
    field(attr, "parallel").value = "";
    resetEdgeForm("");
  }
  render();
  renderInspector();
}

/** Shows the fields of the attribute form for a node or an edge attribute. */
function setAttrKind(kind) {
  const form = $("form-attr");
  for (const radio of form.querySelectorAll('input[name="kind"]')) radio.checked = radio.value === kind;
  for (const part of form.querySelectorAll("[data-kind]")) part.hidden = part.dataset.kind !== kind;
}

function findEdge(u, v) {
  const rec = viewed();
  const key = edgeKey(u, v, rec.directed);
  return content(rec).edges.find((e) => edgeKey(e.u, e.v, rec.directed) === key);
}

// ---------------------------------------------------------------- inspector

/** Fills the two lists with the nodes of the viewed version and shows the selection in them. */
function renderPickers(rec) {
  const [a, b] = S.selected;
  for (const [id, value, none] of [["inspect-node", a, "(none)"], ["inspect-second", b, "(none: the node itself)"]]) {
    const list = $(id);
    if (list.dataset.snapshot !== String(rec.snapshot)) {
      list.replaceChildren(h("option", { value: "" }, none), ...content(rec).nodes.map((n) => h("option", { value: n.id }, fieldText(n.id))));
      list.dataset.snapshot = rec.snapshot;
    }
    list.value = value ?? "";
    // The selection stays when another version is viewed, also if that has no such node.
    if (value !== undefined && list.value !== value) {
      list.append(h("option", { value }, `${fieldText(value)} (not in this version)`));
      list.value = value;
      delete list.dataset.snapshot;
    }
  }
}

/** Shows the edge from `u` to `v` in the inspector and moves the reader there. */
function inspectEdge(u, v) {
  setSelection([u, v]);
  $("inspector").querySelector("h3")?.focus();
}

function renderInspector() {
  const box = $("inspector");
  const rec = viewed();
  const [a, b] = S.selected;
  if (!rec) return;
  renderPickers(rec);
  if (a === undefined) {
    box.replaceChildren(h("p", { class: "muted" }, "Nothing is selected."));
    return;
  }
  const arrow = rec.directed ? "→" : "–";
  const data = content(rec);
  const versionText = (v) => {
    const c = S.commits.get(v);
    return c ? `v${v} ${c.message}` : `v${v}`;
  };
  const parts = [];
  const node = data.nodes.find((n) => n.id === a);
  if (b === undefined) {
    if (!node) {
      parts.push(h("p", {}, `Node ${fieldText(a)} is not in this version.`));
    } else {
      const edges = data.edges.filter((e) => e.u === a || e.v === a);
      const listed = edges.slice(0, 200);
      parts.push(
        h("h3", { tabindex: -1 }, `Node ${fieldText(a)}`),
        h("dl", {}, h("dt", {}, "edges"), h("dd", {}, String(edges.length)), h("dt", {}, "attributes"), h("dd", {}, formatValue(node.attrs))),
        h("ul", { class: "pg-edges", "aria-label": `Edges of ${fieldText(a)}` }, listed.map((e) => h("li", {},
          h("button", { type: "button", onclick: () => inspectEdge(e.u, e.v) }, `${fieldText(e.u)} ${arrow} ${fieldText(e.v)}`), ` ${e.weight}`))),
        listed.length < edges.length ? h("p", { class: "muted small" }, `The first ${listed.length} of ${edges.length} edges; choose the second node above for any other.`) : null,
      );
    }
    if (!S.view.derived) {
      const events = cg.call("node_history", { snapshot: rec.snapshot, id: a });
      parts.push(h("h4", {}, "History on this version's lineage"), h("ol", {}, events.map((e) => h("li", {}, `${e.after ? "added" : "removed"} in ${versionText(e.version)}`))));
    }
  } else {
    const e = findEdge(a, b);
    parts.push(h("h3", { tabindex: -1 }, `Edge ${fieldText(a)} ${arrow} ${fieldText(b)}`));
    if (!e) parts.push(h("p", {}, "No such edge in this version."));
    else if (rec.multigraph) {
      const pair = edgeKey(a, b, rec.directed);
      const parallel = data.parallel.filter((x) => edgeKey(x.u, x.v, rec.directed) === pair);
      parts.push(
        h("p", { class: "muted small" }, `${parallel.length} parallel ${parallel.length === 1 ? "edge" : "edges"}; the algorithms see one of weight ${e.weight}, the smallest.`),
        h("table", {}, h("thead", {}, h("tr", {}, ["key", "weight", "attributes"].map((x) => h("th", {}, x)))),
          h("tbody", {}, parallel.map((x) => h("tr", {}, h("td", {}, fieldText(x.key)), h("td", {}, String(x.weight)), h("td", {}, formatValue(x.attrs)))))),
      );
    } else parts.push(h("dl", {}, h("dt", {}, "weight"), h("dd", {}, String(e.weight)), h("dt", {}, "attributes"), h("dd", {}, formatValue(e.attrs))));
    if (!S.view.derived) {
      const events = cg.call("edge_history", { snapshot: rec.snapshot, u: a, v: b });
      parts.push(h("h4", {}, rec.multigraph ? "History of the smallest weight" : "Weight history"), h("ol", {}, events.map((x) => h("li", {}, `${x.before ?? "absent"} → ${x.after ?? "absent"} in ${versionText(x.version)}`))));
    }
  }
  box.replaceChildren(...parts.filter(Boolean));
}

/** The two lists do what a click and a shift-click on a node do. */
function setupPickers() {
  const [first, second] = [$("inspect-node"), $("inspect-second")];
  const choose = () => setSelection([first.value, second.value].filter((id) => id !== ""));
  first.addEventListener("change", choose);
  second.addEventListener("change", choose);
}

// ---------------------------------------------------------------- answers

/** What the fields of a tool ask for at the moment. */
function question(tool) {
  if (tool === "algorithm") return `${$("algorithm").value} ${$("algorithm-args").value.trim() || "{}"}`;
  const params = $("query-params").value.trim();
  return $("query-text").value.trim() + (/^(\{\s*\})?$/.test(params) ? "" : ` with ${params}`);
}

/** Takes back all that the last run of a tool has left: the answer or the error, the time, the marks
 * and a graph that the panel offered. Nothing of it may be taken for a part of the next one. */
function forget(tool) {
  delete S.answers[tool];
  $(`${tool}-result`).replaceChildren();
  showError(`${tool}-error`, null);
  if (S.marks.by === tool) S.marks = emptyMarks(S.marks.version);
  if (tool === "algorithm") {
    $("algorithm-time").textContent = "";
    S.resultDerived = null;
    collectDerived();
  }
}

/** Shows what a tool has found out about a version, in its panel and on the canvas. */
function answer(tool, rec, marks, children) {
  S.answers[tool] = { version: rec.version, question: question(tool) };
  S.marks = { ...marks, by: tool };
  $(`${tool}-result`).replaceChildren(...children);
  labelAnswer(tool);
  render();
}

/** Shows why a tool has no answer. */
function fail(tool, rec, e) {
  S.answers[tool] = { version: rec.version, question: question(tool), failed: true };
  showError(`${tool}-error`, e);
  render();
}

/** Says what the answer of a tool is about if that is not what its fields ask for, or not the version
 * that is viewed. An error about another version is of no use any more. */
function labelAnswer(tool) {
  const rec = viewed();
  if (S.answers[tool]?.failed && S.answers[tool].version !== rec.version) forget(tool);
  const given = S.answers[tool]?.failed ? undefined : S.answers[tool];
  const elsewhere = given !== undefined && given.version !== rec.version;
  const other = given !== undefined && given.question !== question(tool);
  const panel = $(`${tool}-result`);
  panel.classList.toggle("stale", elsewhere);
  panel.querySelector(":scope > .pg-stale-note")?.remove();
  if (elsewhere || other) {
    panel.prepend(h("p", { class: "pg-stale-note" },
      other ? ["This is the answer to ", h("code", {}, truncate(given.question, 300)), ". "] : [],
      elsewhere ? `Computed on v${given.version}; the canvas shows v${rec.version}, so its marks are hidden.` : []));
  }
  if (tool === "algorithm") $("algorithm-time").hidden = elsewhere || other;
}

/** The page has filled in the fields of a tool anew: an error was about what they held before. */
function askAnew(tool) {
  if (S.answers[tool]?.failed) forget(tool);
  labelAnswer(tool);
}

// ---------------------------------------------------------------- queries

const QUERIES = [
  ["Fastest links", "MATCH (a)-[r]-(b) WHERE id(a) < id(b)\nRETURN id(a) AS a, id(b) AS b, weight(r) AS weight\nORDER BY weight, a LIMIT 8", "{}"],
  ["Degree ranking", "MATCH (n)--(m)\nRETURN id(n) AS node, count(m) AS degree\nORDER BY degree DESC, node LIMIT 10", "{}"],
  ["Within two hops", "MATCH (a)-[p*1..2]-(b) WHERE id(a) = $from AND b <> a\nRETURN DISTINCT id(b) AS reachable ORDER BY reachable", '{"from": "Tokyo"}'],
  ["Hubs (by attribute)", "MATCH (n) WHERE n.kind = 'hub'\nRETURN id(n) AS hub ORDER BY hub", "{}"],
  ["Edges by type", "MATCH (a)-[r]->(b) WHERE startNode(r) = a\nRETURN type(r) AS type, count(*) AS edges, sum(weight(r)) AS total\nORDER BY edges DESC", "{}"],
  ["Triangles", "MATCH (a)--(b)--(c)--(a) WHERE id(a) < id(b) AND id(b) < id(c)\nRETURN id(a) AS a, id(b) AS b, id(c) AS c", "{}"],
];

function runQuery() {
  forget("query");
  const rec = viewed();
  const text = $("query-text").value;
  try {
    const params = jsonInput($("query-params").value, "Parameters") ?? {};
    const t0 = performance.now();
    const result = cg.call("query", { snapshot: rec.snapshot, query: text, params, typed: true });
    const ms = performance.now() - t0;
    const data = content(rec);
    const ids = new Set(data.nodes.map((n) => n.id));
    const marks = emptyMarks(rec.version);
    for (const row of result.rows) {
      for (const v of row) {
        if (typeof v === "string" && ids.has(v)) marks.nodes.add(v);
        if (Array.isArray(v) && v.length === 2 && typeof v[0] === "string" && ids.has(v[0]) && ids.has(v[1])) marks.edges.add(edgeKey(v[0], v[1], rec.directed));
      }
    }
    marks.label = `query: ${result.rows.length} row(s)`;
    const shown = result.rows.slice(0, 500);
    answer("query", rec, marks, [
      h("p", { class: "muted small" }, `${result.rows.length} row(s) in ${ms.toFixed(1)} ms${shown.length < result.rows.length ? `; the first ${shown.length} are shown` : ""}`),
      h("table", {}, h("thead", {}, h("tr", {}, result.columns.map((c) => h("th", {}, c)))),
        h("tbody", {}, shown.map((row) => h("tr", {}, row.map((v) => h("td", {}, truncate(formatCell(v), 1000))))))),
    ]);
  } catch (e) {
    fail("query", rec, e);
    if (e instanceof ChronographError && Number.isInteger(e.details.position)) {
      const area = $("query-text");
      area.focus();
      area.setSelectionRange(e.details.position, Math.min(text.length, e.details.position + 1));
    }
  }
}

// ---------------------------------------------------------------- algorithms

/** The arguments as the page has filled them in last (`text`), and what for: the `selected` nodes,
 * whether the user has `asked` for these, and the `snapshot` that was viewed. */
let proposed = { text: null };

/** Fills in the arguments that the page proposes for the chosen algorithm. They name the selected nodes,
 * unless the viewed version lacks one of them. "Use selection" (`asked`) takes those nodes in any case,
 * and also for arguments that can be left out: the engine says what it cannot find. */
function proposeArguments(asked) {
  const { name, args, selected } = fillArguments({ selected: S.selected, asked, snapshot: viewed().snapshot });
  askAnew("algorithm");
  collectDerived(); // what the field held before may have named one
  if (lacksAnother(name, args)) setStatus(`${name} needs two different nodes, and this graph has only one.`);
  else if (needsAnother(name, selected)) setStatus(`${name} needs two different nodes, so the page proposes the second one.`);
  else if (asked && selected.length === 0) setStatus("No node is selected, so the arguments are what the page proposes.");
  else if (graphsIn(name, args).length) setStatus(`The arguments name the graph that you view now. View another one and run ${name} there to compare the two.`);
}

/** Fills in the arguments for these nodes and this snapshot on the viewed version, and returns them with
 * the nodes that were taken. */
function fillArguments({ selected: wanted, asked, snapshot }) {
  const name = $("algorithm").value;
  const ids = content(viewed()).nodes.map((n) => n.id);
  const selected = asked || wanted.every((id) => ids.includes(id)) ? wanted : [];
  const args = template(name, { ids, selected, snapshot, optional: asked });
  proposed = { selected: wanted, asked, snapshot, text: formatValue(args) };
  $("algorithm-args").value = proposed.text;
  return { name, args, selected };
}

/** Makes the same proposal for the version that is viewed now, which can lack the nodes of the last one.
 * What the user has written stays. So does a graph that the arguments name: it is the one to compare
 * this one with. */
function renewArguments() {
  if ($("algorithm-args").value === proposed.text) fillArguments(proposed);
}

/** The graphs that the arguments in the field name. While they cannot be read, that can be any. */
function argumentGraphs() {
  try {
    return graphsIn($("algorithm").value, jsonInput($("algorithm-args").value, "Arguments"));
  } catch {
    return [...S.derived];
  }
}

function runAlgorithm() {
  forget("algorithm");
  const rec = viewed();
  const name = $("algorithm").value;
  try {
    const args = jsonInput($("algorithm-args").value, "Arguments") ?? {};
    const t0 = performance.now();
    const result = cg.run(rec.snapshot, name, args);
    $("algorithm-time").textContent = `${(performance.now() - t0).toFixed(1)} ms`;
    if (result && typeof result === "object" && "digest" in result && "snapshot" in result) {
      // The new graph belongs to the panel until its next run (see forget).
      S.derived.add(result.snapshot);
      S.resultDerived = result.snapshot;
      const view = () => {
        if (!S.derived.has(result.snapshot) && !S.byHandle.has(result.snapshot)) {
          return setStatus("That graph was released; run the algorithm again to view it.", true);
        }
        viewDerived(result, name);
      };
      answer("algorithm", rec, emptyMarks(rec.version), [
        h("p", {}, `Built a new graph: ${result.nodes} nodes, ${edgeCount(result)}.`),
        h("button", { type: "button", class: "primary", onclick: view }, "View it"),
      ]);
      return;
    }
    const ids = new Set(content(rec).nodes.map((n) => n.id));
    const marks = visualize(name, result, args, { ids, directed: rec.directed, version: rec.version });
    const out = [];
    const values = nodeValues(name, result);
    if (values) {
      const pairs = [...values].sort((p, q) => largestFirst(p[1], q[1])).slice(0, 15);
      out.push(h("table", {}, h("thead", {}, h("tr", {}, h("th", {}, "node"), h("th", {}, valueName(name)))), h("tbody", {}, pairs.map(([id, v]) => h("tr", {}, h("td", {}, fieldText(id)), h("td", {}, fmt(v)))))));
    }
    out.push(h("pre", {}, truncate(formatPretty(result), 4000)));
    answer("algorithm", rec, marks, out);
    if (marks.layout) applyLayout(marks.layout);
  } catch (e) {
    fail("algorithm", rec, e);
  }
}

// ---------------------------------------------------------------- live index

function logIndex(label, info) {
  const s = info.stats ?? {};
  const counters = Object.entries(s).filter(([k, v]) => k !== "reason" && v !== 0 && v !== false).map(([k, v]) => `${k}=${v}`).join(" ");
  $("index-log").prepend(h("li", {}, h("span", { class: `mode ${info.mode}` }, info.mode), ` v${info.version} — ${label}`,
    s.reason ? h("div", { class: "stats" }, `reason: ${s.reason}`) : null,
    h("div", { class: "stats" }, counters || "no work counters"),
    info.error_bound !== undefined ? h("div", { class: "stats" }, `L1 error bound ${info.error_bound.toExponential(2)}`) : null));
}

/** What the live index maintains, in words. */
function indexName({ kind, source }) {
  if (kind === "shortest_paths") return `shortest paths from ${fieldText(source)}`;
  return kind === "components" ? "connected components" : "PageRank";
}

function renderIndexState() {
  $("index-state").textContent = S.index ? `Following “${S.index.branch}”: ${indexName(S.index)}, at v${S.index.version}.` : "No index follows this graph.";
}

/** The marks of the live index, which belong to the version the index is at. */
function indexMarks() {
  const data = cg.call("index_read", { index: S.index.index });
  const marks = emptyMarks(S.index.version);
  if (S.index.kind === "shortest_paths") {
    const directed = S.commits.get(S.index.version)?.directed ?? viewed().directed;
    marks.values = new Map(data.distances);
    for (const [child, parent] of data.tree) marks.edges.add(edgeKey(parent, child, directed));
    marks.label = `distance from ${fieldText(S.index.source)} (index)`;
  } else if (S.index.kind === "components") {
    marks.groups = data.components;
    marks.label = "components (index)";
  } else {
    marks.values = new Map(data.scores);
    marks.label = "PageRank (index)";
  }
  return marks;
}

/** Shows the fields of the chosen kind of index only. */
function showIndexFields() {
  const kind = $("index-kind").value;
  for (const label of document.querySelectorAll("[data-index]")) label.hidden = !label.dataset.index.split(" ").includes(kind);
}

/** Builds the chosen index on the branch head. Only a finished one replaces the one before: after
 * a typo in the source that one goes on. */
function buildIndex() {
  showError("index-error", null);
  const rec = head();
  const kind = $("index-kind").value;
  const fields = { snapshot: rec.snapshot, kind };
  if (kind === "components") fields.weak = rec.directed;
  if (kind !== "pagerank") fields.policy = $("index-policy").value;
  let info;
  let source;
  try {
    // What is left in the field of another kind is not read, whether or not it is an ID.
    if (kind === "shortest_paths") {
      // An empty field names no node, so it stands for the selected or the first one.
      const typed = $("index-source").value;
      source = typed === "" ? S.selected[0] ?? content(rec).nodes[0]?.id ?? "" : readText(typed, "Source node");
      fields.source = source;
    }
    info = cg.call("index", fields);
  } catch (e) {
    showError("index-error", e, S.index ? `\nThe index from before is still active: ${indexName(S.index)}.` : "");
    return;
  }
  dropIndex();
  S.index = { ...info, kind, source, branch: S.branch };
  S.index.marks = indexMarks();
  S.marks = emptyMarks(); // the index is newer than the last run
  // An empty field stays empty: it stands for the node that is selected when the next index is built.
  if (kind === "shortest_paths" && $("index-source").value !== "") $("index-source").value = fieldText(source);
  logIndex(`${indexName(S.index)}, built on “${rec.message}”`, info);
  renderIndexState();
  viewVersion(rec.version);
  setStatus(`Index built on the head of “${S.branch}”. Commit, merge or revert on this branch to watch it update.`);
}

/** Moves the live index to `rec`, a new head of its branch. Returns what the status line has to add:
 * an index that cannot follow (its source node was removed, for example) stops. */
function advanceIndex(rec) {
  showError("index-error", null); // that was about the head before
  if (!S.index || S.index.branch !== S.branch) return "";
  try {
    const info = cg.call("index_at", { index: S.index.index, snapshot: rec.snapshot });
    cg.release([], [S.index.index]);
    S.index = { ...S.index, ...info };
    S.index.marks = indexMarks();
    logIndex(rec.message || "(no message)", info);
    return "";
  } catch (e) {
    const stopped = `The live index (${indexName(S.index)}) stopped: ${describe(e)}`;
    showError("index-error", new Error(stopped));
    dropIndex();
    return ` ${stopped}.`;
  } finally {
    renderIndexState();
  }
}

/** Ends the live index; what it drew goes with it. */
function dropIndex() {
  if (S.index) cg.release([], [S.index.index]);
  S.index = null;
  renderIndexState();
}

// ---------------------------------------------------------------- files

function download() {
  const rec = viewed();
  const { data } = cg.call("to_bytes", { snapshot: rec.snapshot });
  const bytes = Uint8Array.from(atob(data), (c) => c.charCodeAt(0));
  const url = URL.createObjectURL(new Blob([bytes], { type: "application/octet-stream" }));
  const a = h("a", { href: url, download: `chronograph-v${rec.version.replace(":", "-")}.cgs` });
  document.body.append(a);
  a.click();
  a.remove();
  setTimeout(() => URL.revokeObjectURL(url), 1000);
  setStatus(`Downloaded ${bytes.length} bytes (snapshot format, readable by the Rust and Python bindings).`);
}

/** Opens a snapshot file in place of the current graph. Reading takes time, in which the user can
 * ask for another graph or go on with this one: the last request wins, and nobody's work is
 * replaced by a file that they have stopped waiting for. */
async function importFile(file) {
  const request = { changed: false };
  opening = request;
  setStatus(`Reading ${file.name}…`);
  let bytes;
  let failure;
  try {
    bytes = new Uint8Array(await file.arrayBuffer());
  } catch (e) {
    failure = e;
  }
  if (opening !== request) return;
  opening = null;
  if (failure) return setStatus(`Cannot read ${file.name}: ${failure.name}: ${failure.message}. The previous graph is unchanged.`, true);
  if (request.changed) return setStatus(`${file.name} was not opened, because you went on with this graph while it was being read. Open it again to replace this graph.`, true);
  try {
    let binary = "";
    for (let i = 0; i < bytes.length; i += 0x8000) binary += String.fromCharCode(...bytes.subarray(i, i + 0x8000));
    const summary = cg.call("from_bytes", { data: btoa(binary) });
    const rec = replaceSession(() => {
      const opened = remember({ ...summary, message: summary.message || file.name });
      S.branches.set("main", opened.version);
      return opened;
    });
    setStatus(`Opened ${file.name}: ${rec.nodes} nodes, ${edgeCount(rec)} (content digest ${rec.digest.slice(0, 12)}…).`);
  } catch (e) {
    setStatus(`Cannot open ${file.name}: ${describe(e)}. The previous graph is unchanged.`, true);
  }
}

// ---------------------------------------------------------------- wiring

/** A field of one line drops the line breaks of what is pasted or dropped into it, so that the ID
 * "A\nB" would become AB, another node's. It becomes the JSON string "A\nB" instead. */
function keepLineBreaks(input) {
  const insert = (event, data) => {
    if (!/[\r\n]/.test(data)) return;
    event.preventDefault();
    const pasted = event.type === "paste";
    const before = pasted ? input.value.slice(0, input.selectionStart) : "";
    const after = pasted ? input.value.slice(input.selectionEnd) : "";
    input.value = before.startsWith('"') ? before + JSON.stringify(data).slice(1, -1) + after : fieldText(before + data + after);
    input.dispatchEvent(new Event("input", { bubbles: true }));
  };
  input.addEventListener("paste", (event) => insert(event, event.clipboardData.getData("text/plain")));
  input.addEventListener("drop", (event) => insert(event, event.dataTransfer.getData("text/plain")));
}

/** The key that a field names. An empty field names none: the empty key is written `""`. */
function parallelKey(form, name, u, v) {
  if (field(form, name).value !== "") return textOf(form, name, "Key");
  const keys = [...staged().edges(u, v).keys()].map(fieldText);
  throw new Error(`enter the key of the edge${keys.length ? `: ${keys.join(", ")}` : ""}`);
}

/** The edit that a button of the edge form stands for on a multigraph, whose edges change one by one.
 * "Set" makes the edge what the form shows; what it has already is no part of the edit. */
function parallelEdit(form, which, u, v) {
  const edges = staged().edges(u, v);
  const isNew = which === "add";
  // The number for an edge without a key is settled now: the list shows what will be committed.
  const key = isNew && field(form, "key").value === "" ? freeKey(edges) : parallelKey(form, "key", u, v);
  if (which === "remove") return { op: "remove_parallel_edge", u, v, key };
  const weight = parseWeight(field(form, "weight").value);
  const attrs = attrsInput(field(form, "attrs").value);
  if (isNew) return { op: "add_parallel_edge", u, v, key, weight, attrs };
  const edge = edges.get(key);
  if (!edge) throw new Error(noEdge({ u, v, key }));
  const edit = changeOf({ u, v, key }, edge, { weight, attrs: attrs ?? edge.attrs });
  if (!edit) throw new Error("there is nothing to set: the edge has this weight and these attributes");
  return edit;
}

function setupForms() {
  // Every form is there to change the graph, so its use counts before a field is read. A form without a
  // name that it needs is never sent: the browser stops it, and says "invalid" to the field alone.
  for (const form of document.querySelectorAll("form")) {
    for (const type of ["input", "invalid", "submit"]) form.addEventListener(type, touch, true);
  }
  for (const input of document.querySelectorAll("input[data-exact]")) keepLineBreaks(input);
  for (const name of ["weight", "attrs"]) live[name] = liveField(field($("form-edge"), name));
  for (const name of ["u", "v", "key"]) field($("form-edge"), name).addEventListener("input", renderEdgeForm);
  const formError = (e) => setStatus(describe(e), true);
  const button = (event) => event.submitter?.name;
  $("form-node").addEventListener("submit", (event) => {
    event.preventDefault();
    const f = event.target;
    try {
      const id = textOf(f, "node", "ID");
      if (button(event) === "remove") stage({ op: "remove_node", id });
      else stage({ op: "add_node", id, attrs: attrsInput(field(f, "attrs").value) });
    } catch (e) { formError(e); }
  });
  $("form-edge").addEventListener("submit", (event) => {
    event.preventDefault();
    const f = event.target;
    try {
      const [u, v] = [textOf(f, "u", "From"), textOf(f, "v", "To")];
      const which = button(event);
      if (head().multigraph) stage(parallelEdit(f, which, u, v));
      else if (which === "remove") stage({ op: "remove_edge", u, v });
      else stage({ op: which === "set" ? "set_weight" : "add_edge", u, v, weight: parseWeight(field(f, "weight").value) });
      if (which !== "remove") resetEdgeForm();
    } catch (e) { formError(e); }
  });
  for (const radio of $("form-attr").querySelectorAll('input[name="kind"]')) radio.addEventListener("change", () => setAttrKind(radio.value));
  $("form-attr").addEventListener("submit", (event) => {
    event.preventDefault();
    const f = event.target;
    try {
      const edge = field(f, "kind").value === "edge";
      const [id, u, v] = edge ? [undefined, textOf(f, "u", "From"), textOf(f, "v", "To")] : [textOf(f, "node", "Node ID")];
      if (edge ? !u || !v : !id) throw new Error(edge ? "enter both endpoints of the edge" : "enter the node ID");
      const key = textOf(f, "key", "Key");
      const remove = button(event) === "remove";
      const value = remove ? undefined : jsonInput(field(f, "value").value, "Value");
      if (!remove && value === undefined) throw new Error("enter a JSON value, for example \"blue\" or 3");
      if (edge && head().multigraph) {
        const names = { u, v, key: parallelKey(f, "parallel", u, v), attr: key };
        stage(remove ? { op: "remove_parallel_edge_attr", ...names } : { op: "set_parallel_edge_attr", ...names, value });
      } else if (edge) stage(remove ? { op: "remove_edge_attr", u, v, key } : { op: "set_edge_attr", u, v, key, value });
      else stage(remove ? { op: "remove_node_attr", id, key } : { op: "set_node_attr", id, key, value });
    } catch (e) { formError(e); }
  });
  $("form-commit").addEventListener("submit", (event) => {
    event.preventDefault();
    const f = event.target;
    let timestamp;
    try {
      const t = field(f, "timestamp").value.trim();
      timestamp = t ? parseInteger(t, "the timestamp") : undefined;
    } catch (e) { formError(e); return; }
    const message = field(f, "message");
    if (commitPending(message.value || `${S.pending.length} edit(s)`, timestamp)) message.value = "";
  });
  field($("form-commit"), "discard").addEventListener("click", () => setPending([]));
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
  $("load-sample").addEventListener("click", () => loadSample(sample.value));
  $("export").addEventListener("click", download);
  $("import").addEventListener("change", (event) => { const f = event.target.files?.[0]; if (f) importFile(f); event.target.value = ""; });
  $("branch").addEventListener("change", (event) => {
    checkout(event.target.value);
    if (misfits()) setStatus(misfits().trim(), true);
  });
  $("form-branch").addEventListener("submit", (event) => { event.preventDefault(); newBranch(); });
  $("merge").addEventListener("click", mergeBranch);
  $("revert").addEventListener("click", revertViewed);
  $("compare").addEventListener("click", compareWithHead);
  $("scrub").addEventListener("input", (event) => {
    const e = scrubHistory[Number(event.target.value)];
    if (e) viewVersion(ensureVersion(e.version));
  });
  $("relayout").addEventListener("click", () => relayout(true));
  $("zoom-in").addEventListener("click", () => zoom(1.25));
  $("zoom-out").addEventListener("click", () => zoom(0.8));
  $("fit").addEventListener("click", fit);
  $("clear-highlight").addEventListener("click", () => {
    S.marks = emptyMarks();
    if (S.index) S.index.marks = null; // it draws again when it has followed the next commit
    S.compare = null;
    S.selected = [];
    refreshView();
  });
  $("show-weights").addEventListener("change", render);
  $("show-labels").addEventListener("change", render);
  $("query-examples").replaceChildren(...QUERIES.map(([title], i) => h("option", { value: i }, title)));
  const setQuery = (i) => { $("query-text").value = QUERIES[i][1]; $("query-params").value = QUERIES[i][2]; };
  $("query-examples").addEventListener("change", (event) => { setQuery(Number(event.target.value)); askAnew("query"); });
  setQuery(0);
  for (const id of ["query-text", "query-params", "algorithm-args"]) $(id).addEventListener("input", () => labelAnswer(id.split("-")[0]));
  $("run-query").addEventListener("click", runQuery);
  const algorithms = $("algorithm");
  const rest = version.algorithms.filter((a) => !FEATURED.includes(a)).sort();
  algorithms.replaceChildren(
    h("optgroup", { label: "Featured" }, FEATURED.filter((a) => version.algorithms.includes(a)).map((a) => h("option", { value: a }, a))),
    h("optgroup", { label: `All ${version.algorithms.length} algorithms` }, rest.map((a) => h("option", { value: a }, a))),
  );
  algorithms.addEventListener("change", () => proposeArguments(false));
  $("fill-args").addEventListener("click", () => proposeArguments(true));
  $("run-algorithm").addEventListener("click", runAlgorithm);
  $("index-kind").addEventListener("change", () => { showIndexFields(); showError("index-error", null); });
  showIndexFields(); // a browser may restore the choice when the page is loaded again
  $("build-index").addEventListener("click", buildIndex);
  $("drop-index").addEventListener("click", () => { dropIndex(); showError("index-error", null); render(); setStatus("Index stopped."); });
  setupForms();
  setupTabs();
  setupLog();
  setupCanvas();
  setupPickers();
  window.addEventListener("resize", () => renderLog());
  new ResizeObserver(refit).observe($("canvas"));
}

async function main() {
  const engine = $("engine");
  try {
    const t0 = performance.now();
    cg = await load(new URL("./chronograph.wasm", import.meta.url));
    const version = cg.version();
    engine.textContent = `engine ${version.version} · ${version.algorithms.length} algorithms · loaded in ${(performance.now() - t0).toFixed(0)} ms`;
    engine.classList.add("ready");
    setup(version);
    loadSample("rail");
    proposeArguments(false);
    window.chronograph = cg; // for exploration from the developer console
  } catch (e) {
    engine.textContent = `engine failed to load: ${e.message}`;
    engine.classList.add("failed");
    setStatus(`The WebAssembly engine could not be loaded (${e.message}). The playground needs a browser with WebAssembly and BigInt support.`, true);
  }
}

main();
