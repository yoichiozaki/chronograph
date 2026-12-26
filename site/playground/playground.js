// Chronograph Playground: a versioned-graph editor running the real engine (WebAssembly).
// Everything here talks to the engine through chronograph.js; see docs/wasm.md for the protocol.

import { ChronographError, load } from "./chronograph.js";
import { ARROW, edgeShape, freeAngle, loopShape } from "./drawing.js";
import { compareValues, edgeKey, fieldText, formatCell, formatId, formatNumber, formatPretty, formatValue, parseInteger, parseJson, parseWeight, readText, toNumber, truncate } from "./values.js";

const $ = (id) => document.getElementById(id);
const NS = "http://www.w3.org/2000/svg";
const PALETTE = ["#2563eb", "#db2777", "#059669", "#d97706", "#7c3aed", "#0891b2", "#dc2626", "#65a30d", "#9333ea", "#0d9488", "#ea580c", "#4f46e5"];
const LANES = ["var(--lane-0)", "var(--lane-1)", "var(--lane-2)", "var(--lane-3)", "var(--lane-4)", "var(--lane-5)"];

let cg = null;
/** The request to open a file that is being read, if any. A later request takes its place, and
 * once the user goes on with the current graph (`changed`) the file no longer replaces that. */
let opening = null;

const S = {
  commits: new Map(), // version -> record (summary + branch, mergeOf, order)
  byHandle: new Map(), // snapshot handle -> version
  branches: new Map(), // branch name -> head version
  branchOrder: [],
  branch: "main",
  view: null, // { version } or { derived: summary, title }
  compare: null, // version diffed against the viewed one
  pending: [],
  failedEdit: -1,
  positions: new Map(),
  selected: [], // a node, or the two ends of an edge (the same node twice for a loop)
  cursor: null, // the node where the Tab key enters the graph
  marks: emptyMarks(),
  cache: new Map(), // snapshot handle -> content
  diffs: new Map(), // "old->new" -> diff
  derived: new Set(), // handles of operator results not kept as branches
  resultDerived: null, // the operator result the algorithm panel shows (kept until the next run)
  index: null,
  order: 0,
  transform: { x: 0, y: 0, k: 1 },
};

/** Marks drawn over the graph; `version` is the version they were computed on, and they are
 * drawn only while that version is viewed. */
function emptyMarks(version = null) {
  return { version, nodes: new Set(), edges: new Set(), path: [], values: null, groups: null, edgeLabels: new Map(), label: "", ofIndex: false };
}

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
/** Writes a string into such a field so that textOf reads the same one: assigned as it is, the
 * ID "A\nB" would lose its line break and name the node AB. */
const fill = (form, name, text) => { field(form, name).value = fieldText(text); };
const head = (branch = S.branch) => S.commits.get(S.branches.get(branch));
const viewed = () => (S.view?.derived ? S.view.derived : S.commits.get(S.view?.version));
const isHeadView = () => !S.view?.derived && S.view?.version === S.branches.get(S.branch);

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
    compare: null, pending: [], failedEdit: -1, positions: new Map(), selected: [], cursor: null, marks: emptyMarks(), cache: new Map(),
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
    viewVersion(S.branches.get(S.branch));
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
  for (const id of ["query-result", "algorithm-result"]) {
    $(id).replaceChildren();
    delete $(id).dataset.version;
  }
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

/** Notes that the user works on the current graph, so that a file still being read must not
 * replace it. */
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

/** Releases derived graphs (operator results) that are neither viewed (`keep`), shown in the
 * algorithm panel (which owns its result until the next run) nor kept as a branch, and forgets
 * their cached content. */
function collectDerived(keep) {
  const live = (h) => h === keep || h === S.resultDerived || S.byHandle.has(h);
  const drop = [...S.derived].filter((h) => !live(h));
  if (drop.length) cg.release(drop);
  for (const h of drop) S.cache.delete(h);
  S.derived = new Set([...S.derived].filter(live));
}

function viewVersion(version) {
  S.view = { version };
  S.compare = null;
  collectDerived(null);
  refreshView();
}

function viewDerived(summary, title) {
  S.view = { derived: summary, title };
  S.compare = null;
  S.marks = emptyMarks();
  collectDerived(summary.snapshot);
  refreshView();
}

function refreshView() {
  const rec = viewed();
  if (!rec) return;
  // The live index draws its overlay whenever its own version is viewed (and nothing newer was
  // computed on that version); other versions show no marks of another version.
  if (S.index && S.index.version === rec.version && S.marks.version !== rec.version) S.marks = indexMarks();
  const placed = placeNewNodes(content(rec));
  render();
  if (placed && S.positions.size > placed) fit();
  renderTitle();
  renderBanner();
  renderLog();
  renderScrub();
  renderInspector();
  for (const id of ["query-result", "algorithm-result"]) labelStale(id, rec);
}

/** Labels a result panel that was computed on another version than the viewed one. */
function labelStale(id, rec) {
  const panel = $(id);
  const version = panel.dataset.version;
  const stale = Boolean(version) && version !== rec.version;
  panel.classList.toggle("stale", stale);
  let note = panel.querySelector(":scope > .pg-stale-note");
  if (!stale) {
    note?.remove();
    return;
  }
  if (!note) {
    note = h("p", { class: "pg-stale-note" });
    panel.prepend(note);
  }
  note.textContent = `Computed on v${version}; the canvas shows v${rec.version}, so its marks are hidden.`;
}

function refreshAll() {
  renderBranches();
  renderPending();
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
  renderParallel();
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

/** Creates a branch at the viewed graph and checks it out; both the branch form and the banner
 * buttons come here. A derived graph (an operator result) starts a new lineage, so it is first
 * remembered as the branch's root commit. */
function newBranch() {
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
  touch();
  branchAt(name, version);
  input.value = "";
  S.branch = name;
  viewVersion(S.branches.get(name));
  renderBranches();
  setStatus(`Created and checked out branch “${name}”. Commits now go on top of it.`);
}

function mergeBranch() {
  const other = $("merge-from").value;
  if (!other || !S.branches.has(other)) return setStatus("Create another branch first.", true);
  const ours = head();
  const theirs = head(other);
  try {
    const rec = remember(cg.merge(ours.snapshot, theirs.snapshot, `Merge ${other} into ${S.branch}`), { mergeOf: theirs.version });
    touch();
    S.branches.set(S.branch, rec.version);
    const note = advanceIndex(rec);
    viewVersion(rec.version);
    setStatus(`Merged “${other}” into “${S.branch}” (three-way merge from their common ancestor).${note}`);
  } catch (e) {
    setStatus(describe(e), true);
  }
}

function revertViewed() {
  if (S.view.derived) return;
  try {
    const rec = remember(cg.call("revert", { snapshot: head().snapshot, version: S.view.version, message: `Revert “${S.commits.get(S.view.version).message}”` }));
    touch();
    S.branches.set(S.branch, rec.version);
    const note = advanceIndex(rec);
    viewVersion(rec.version);
    setStatus(`Reverted: a new commit applies the inverse of that commit's own changes.${note}`);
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

function stage(edit) {
  touch();
  S.pending.push(edit);
  S.failedEdit = -1;
  renderPending();
  render();
}

function describeEdit(e) {
  const attrs = e.attrs && Object.keys(e.attrs).length ? ` ${formatValue(e.attrs)}` : "";
  const [id, u, v, key] = [e.id, e.u, e.v, e.key].map((x) => (x === undefined ? x : formatId(x)));
  switch (e.op) {
    case "add_node": return `+ node ${id}${attrs}`;
    case "remove_node": return `− node ${id}`;
    case "add_edge": return `+ edge ${u} → ${v} (${e.weight})${attrs}`;
    case "set_weight": return `~ weight ${u} → ${v} = ${e.weight}`;
    case "remove_edge": return `− edge ${u} → ${v}`;
    case "set_node_attr": return `~ node ${id}.${key} = ${formatValue(e.value)}`;
    case "remove_node_attr": return `− node ${id}.${key}`;
    case "set_edge_attr": return `~ edge (${u} → ${v}).${key} = ${formatValue(e.value)}`;
    case "remove_edge_attr": return `− edge (${u} → ${v}).${key}`;
    case "add_parallel_edge": return `+ edge ${u} → ${v} [${key ?? "next free number"}] (${e.weight})${attrs}`;
    case "set_parallel_edge": return `~ edge ${u} → ${v} [${key}] = ${e.weight}${attrs || " {}"}`;
    case "remove_parallel_edge": return `− edge ${u} → ${v} [${key}]`;
    default: return formatValue(e);
  }
}

function renderPending() {
  const list = $("pending");
  const at = [...list.querySelectorAll("button")].indexOf(document.activeElement);
  list.replaceChildren(...S.pending.map((e, i) => h("li", { class: i === S.failedEdit ? "failed" : "" }, describeEdit(e),
    h("button", { type: "button", title: "Unstage", "aria-label": `Unstage ${describeEdit(e)}`, onclick: () => { S.pending.splice(i, 1); S.failedEdit = -1; renderPending(); render(); } }, "✕"))));
  $("pending-count").textContent = String(S.pending.length);
  renderParallel();
  // After the last edit is unstaged, the field below is the next thing to use.
  if (at >= 0) (list.querySelectorAll("button")[Math.min(at, S.pending.length - 1)] ?? field($("form-commit"), "message")).focus();
}

/** The parallel edges between `u` and `v` in the working state of the checked-out branch: those of
 * its head, changed by the staged edits; key -> { weight, attrs }. */
function parallelEdges(u, v) {
  const rec = head();
  const pair = edgeKey(u, v, rec.directed);
  const found = new Map(content(rec).parallel.filter((e) => edgeKey(e.u, e.v, rec.directed) === pair).map((e) => [e.key, e]));
  for (const e of S.pending) {
    if (e.op === "remove_node" && (e.id === u || e.id === v)) found.clear();
    if (e.u === undefined || edgeKey(e.u, e.v, rec.directed) !== pair) continue;
    if (e.op === "remove_parallel_edge") found.delete(e.key);
    // A key left to the engine: the number of parallel edges, or the next one that is free.
    let n = found.size;
    while (e.key === undefined && found.has(String(n))) n += 1;
    if (e.op === "add_parallel_edge" || e.op === "set_parallel_edge") found.set(e.key ?? String(n), { weight: e.weight, attrs: e.attrs ?? {} });
  }
  return found;
}

/** The edit that gives a parallel edge another weight or other attributes. The engine replaces
 * both, so what does not change is taken from the edge as it is. */
function changeParallel(u, v, key, change) {
  const edge = parallelEdges(u, v).get(key);
  if (!edge) throw new Error(`no edge with the key ${fieldText(key)} connects ${fieldText(u)} and ${fieldText(v)}`);
  return { op: "set_parallel_edge", u, v, key, weight: edge.weight, attrs: edge.attrs, ...change(edge) };
}

/** Shows the fields that the kind of graph has, and for a multigraph the parallel edges between
 * the two nodes of the edge form, each a button that fills in the form. */
function renderParallel() {
  const multi = Boolean(head()?.multigraph);
  for (const part of document.querySelectorAll("[data-graph]")) part.hidden = !multi;
  const form = $("form-edge");
  field(form, "set").textContent = multi ? "Set" : "Set weight";
  const list = $("parallel");
  list.replaceChildren();
  if (!multi) return;
  let edges;
  try {
    edges = parallelEdges(textOf(form, "u"), textOf(form, "v"));
  } catch {
    return; // half a JSON string: still being typed
  }
  const pick = (key, { weight, attrs }) => () => {
    fill(form, "key", key);
    field(form, "weight").value = String(weight);
    field(form, "attrs").value = formatValue(attrs);
    fill($("form-attr"), "parallel", key);
    field(form, "weight").focus();
  };
  list.append(...[...edges].map(([key, edge]) => h("li", {}, h("button", { type: "button", onclick: pick(key, edge) }, fieldText(key)), ` ${edge.weight} ${formatValue(edge.attrs)}`)));
}

function commitPending(message, timestamp) {
  const parent = head();
  let rec;
  try {
    rec = remember(cg.commit(parent.snapshot, S.pending, message, timestamp));
  } catch (e) {
    S.failedEdit = e instanceof ChronographError && Number.isInteger(e.details.index) ? e.details.index : -1;
    renderPending();
    setStatus(`Nothing was committed. ${describe(e)}`, true);
    return false;
  }
  touch();
  S.branches.set(S.branch, rec.version);
  S.pending = [];
  S.failedEdit = -1;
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

/** Positions nodes seen for the first time near their neighbors; returns how many were placed. */
function placeNewNodes(data) {
  let placed = 0;
  const neighbors = new Map();
  for (const e of data.edges) {
    neighbors.set(e.u, [...(neighbors.get(e.u) ?? []), e.v]);
    neighbors.set(e.v, [...(neighbors.get(e.v) ?? []), e.u]);
  }
  for (const n of data.nodes) {
    if (S.positions.has(n.id)) continue;
    const c = centroid(neighbors.get(n.id) ?? []);
    const angle = Math.random() * Math.PI * 2;
    S.positions.set(n.id, c ? { x: c.x + 40 * Math.cos(angle), y: c.y + 40 * Math.sin(angle) } : { x: 260 * Math.cos(angle), y: 260 * Math.sin(angle) });
    placed++;
  }
  return placed;
}

function relayout(animate = true) {
  const rec = viewed();
  if (!rec || rec.nodes === 0) return;
  let layout;
  try {
    layout = cg.run(rec.snapshot, rec.nodes <= 60 ? "kamada_kawai_layout" : "spring_layout", rec.nodes <= 60 ? { weighted: false } : { seed: 1, iterations: 120 });
  } catch {
    layout = cg.run(rec.snapshot, "circular_layout");
  }
  applyLayout(layout, animate);
}

function applyLayout(pairs, animate = true) {
  const scale = 300 * Math.max(1, Math.sqrt(pairs.length / 30));
  const target = new Map(pairs.map(([id, [x, y]]) => [id, { x: x * scale, y: y * scale }]));
  if (!animate) {
    for (const [id, p] of target) S.positions.set(id, p);
    render();
    fit();
    return;
  }
  const start = new Map([...target.keys()].map((id) => [id, { ...(S.positions.get(id) ?? target.get(id)) }]));
  const t0 = performance.now();
  const step = (now) => {
    const t = Math.min(1, (now - t0) / 500);
    const ease = t * (2 - t);
    for (const [id, p] of target) {
      const s = start.get(id);
      S.positions.set(id, { x: s.x + (p.x - s.x) * ease, y: s.y + (p.y - s.y) * ease });
    }
    render();
    if (t < 1) requestAnimationFrame(step);
    else fit();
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
  if (rec.multigraph) {
    for (const e of edges.values()) {
      const { length } = Object.keys(e.attrs);
      if (length > 1) e.label = `${e.weight} (least of ${length})`;
    }
  }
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
    for (const e of S.pending) {
      if (e.op === "add_node" && !nodes.has(e.id)) nodes.set(e.id, { id: e.id, attrs: e.attrs ?? {}, state: "staged" });
      if (e.op === "add_edge" || e.op === "add_parallel_edge") {
        const key = edgeKey(e.u, e.v, directed);
        if (!edges.has(key)) edges.set(key, { u: e.u, v: e.v, weight: e.weight, attrs: {}, state: "staged", label: String(e.weight) });
      }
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
  // Marks computed on another version (before a checkout, a scrub or a commit) are not drawn.
  const marks = S.marks.version === rec.version ? S.marks : emptyMarks(rec.version);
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
  const pathEdges = new Set();
  for (let i = 0; i + 1 < marks.path.length; i++) pathEdges.add(edgeKey(marks.path[i], marks.path[i + 1], m.directed));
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
    if (pathEdges.has(key) || (!m.directed && pathEdges.has(edgeKey(e.v, e.u, false)))) classes.push("path");
    if (marks.edges.has(key)) classes.push("marked");
    if (key === selectedEdge) classes.push("selected");
    const g = svg("g", { class: classes.join(" "), "data-edge": key }, edgeLayer);
    const line = svg("path", { class: "line" }, g);
    if (m.directed) line.setAttribute("marker-end", "url(#arrow)");
    if (e.state === "staged") line.setAttribute("stroke-dasharray", "5 4");
    // A line is too thin to point at.
    const hit = svg("path", { class: "hit" }, g);
    const extra = marks.edgeLabels.get(key);
    const text = showWeights || extra !== undefined ? svg("text", {}, g) : null;
    if (text) text.textContent = extra !== undefined ? `${e.label} · ${extra}` : e.label;
    const title = svg("title", {}, g);
    title.textContent = `${fieldText(e.u)} ${m.directed ? "→" : "–"} ${fieldText(e.v)}: ${e.label}${Object.keys(e.attrs ?? {}).length ? `\n${formatValue(e.attrs)}` : ""}`;
    const twin = m.directed && e.u !== e.v && m.edges.has(edgeKey(e.v, e.u, true));
    elements.edges.push({ e, lines: [line, hit], text, ends: { end: m.directed }, twin, around: e.u === e.v ? around.get(e.u) : null });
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
  renderLegend(marks, least, most);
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

function renderLegend(marks, least, most) {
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
    items.push(h("span", {}, marks.label));
  }
  if (S.pending.length && isHeadView()) items.push(h("span", {}, h("i", { style: "border:2px dashed var(--accent)" }), `${S.pending.length} staged edit(s)`));
  if (!items.length) items.push(h("span", {}, "Marks from queries, algorithms, diffs and indexes appear here."));
  box.replaceChildren(...items);
}

function fit() {
  const canvas = $("canvas");
  const ids = [...elements.nodes.keys()];
  if (!ids.length) {
    S.transform = { x: canvas.clientWidth / 2, y: canvas.clientHeight / 2, k: 1 };
    render();
    return;
  }
  let minX = Infinity; let minY = Infinity; let maxX = -Infinity; let maxY = -Infinity;
  for (const id of ids) {
    const p = S.positions.get(id);
    if (!p) continue;
    minX = Math.min(minX, p.x); minY = Math.min(minY, p.y); maxX = Math.max(maxX, p.x); maxY = Math.max(maxY, p.y);
  }
  const w = canvas.clientWidth || 800;
  const hgt = canvas.clientHeight || 600;
  const pad = 60;
  const k = Math.min(2, Math.min((w - 2 * pad) / Math.max(1, maxX - minX), (hgt - 2 * pad) / Math.max(1, maxY - minY)));
  S.transform = { k, x: w / 2 - ((minX + maxX) / 2) * k, y: hgt / 2 - ((minY + maxY) / 2) * k };
  render();
}

function applyTransform() {
  $("world")?.setAttribute("transform", `translate(${S.transform.x},${S.transform.y}) scale(${S.transform.k})`);
}

/** Zooms by `factor` around a point of the canvas, its middle by default. */
function zoom(factor, px = $("canvas").clientWidth / 2, py = $("canvas").clientHeight / 2) {
  const { x, y, k } = S.transform;
  const nk = Math.min(6, Math.max(0.1, k * factor));
  S.transform = { k: nk, x: px - ((px - x) / k) * nk, y: py - ((py - y) / k) * nk };
  applyTransform();
}

/** Puts the focus on a node, and the node into view if it is outside the canvas. */
function focusNode(id) {
  const p = S.positions.get(id);
  const { x, y, k } = S.transform;
  const { clientWidth: w, clientHeight: hgt } = $("canvas");
  const pad = 30;
  const inside = (at, size) => Math.max(pad, Math.min(size - pad, at));
  const [sx, sy] = [p.x * k + x, p.y * k + y];
  S.transform = { k, x: x + inside(sx, w) - sx, y: y + inside(sy, hgt) - sy };
  applyTransform();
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
      drag = { kind: "pan", edge: edge?.dataset.edge, start, moved: false, origin: { ...S.transform } };
      canvas.classList.add("panning");
    }
  });
  canvas.addEventListener("pointermove", (event) => {
    if (!drag) return;
    const dx = event.clientX - drag.start.x;
    const dy = event.clientY - drag.start.y;
    if (Math.hypot(dx, dy) > 4) drag.moved = true;
    if (drag.kind === "pan") {
      S.transform = { ...drag.origin, x: drag.origin.x + dx, y: drag.origin.y + dy };
      applyTransform();
    } else if (drag.moved) {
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
    fill(node, "node", a);
    fill(edge, "u", a);
    fill(attr, "node", a);
    fill(attr, "u", a);
    setAttrKind(b === undefined ? "node" : "edge");
  }
  if (b !== undefined) {
    fill(edge, "v", b);
    fill(attr, "v", b);
    const e = findEdge(a, b);
    if (e) field(edge, "weight").value = String(e.weight);
  }
  if (a !== undefined) {
    // The key and the attributes in the form were those of another edge.
    for (const [form, name] of [[edge, "key"], [edge, "attrs"], [attr, "parallel"]]) field(form, name).value = "";
    renderParallel();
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
  showError("query-error", null);
  const rec = viewed();
  let params;
  try {
    params = jsonInput($("query-params").value, "Parameters") ?? {};
  } catch (e) {
    showError("query-error", e);
    return;
  }
  const text = $("query-text").value;
  try {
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
    S.marks = marks;
    render();
    const panel = $("query-result");
    panel.dataset.version = rec.version;
    panel.classList.remove("stale");
    const shown = result.rows.slice(0, 500);
    panel.replaceChildren(
      h("p", { class: "muted small" }, `${result.rows.length} row(s) in ${ms.toFixed(1)} ms${shown.length < result.rows.length ? `; the first ${shown.length} are shown` : ""}`),
      h("table", {}, h("thead", {}, h("tr", {}, result.columns.map((c) => h("th", {}, c)))),
        h("tbody", {}, shown.map((row) => h("tr", {}, row.map((v) => h("td", {}, truncate(formatCell(v), 1000))))))),
    );
  } catch (e) {
    showError("query-error", e);
    if (e instanceof ChronographError && Number.isInteger(e.details.position)) {
      const area = $("query-text");
      area.focus();
      area.setSelectionRange(e.details.position, Math.min(text.length, e.details.position + 1));
    }
  }
}

// ---------------------------------------------------------------- algorithms

const FEATURED = [
  "pagerank", "betweenness_centrality", "closeness_centrality", "louvain_communities", "leiden_communities", "label_propagation",
  "core_number", "shortest_path", "k_shortest_paths", "minimum_spanning_forest", "maximum_flow", "minimum_cut", "articulation_points",
  "bridges", "greedy_color", "max_clique", "topological_sort", "traveling_salesman_problem", "kamada_kawai_layout", "spring_layout",
];

function pick() {
  const rec = viewed();
  const ids = content(rec).nodes.map((n) => n.id);
  const a = S.selected[0] ?? ids[0] ?? "a";
  const b = S.selected[1] ?? ids[ids.length - 1] ?? "b";
  return [a, b, ids];
}

function template(name) {
  const [a, b, ids] = pick();
  const rec = viewed();
  switch (name) {
    case "shortest_path": case "shortest_path_length": case "all_shortest_paths": case "bidirectional_dijkstra": case "has_path":
    case "dijkstra_path": case "dijkstra_path_length": case "bellman_ford_path":
      return { source: a, target: b };
    case "k_shortest_paths": return { source: a, target: b, k: 3 };
    case "single_source_shortest_path_length": return { node: a };
    case "bfs": case "dfs": case "bfs_edges": return { source: a };
    case "descendants": case "ancestors": return { node: a };
    case "dominator_tree": return { root: a };
    case "bfs_layers": return { sources: [a] };
    case "maximum_flow": case "maximum_flow_value": case "minimum_cut": return { source: a, sink: b };
    case "voronoi_cells": return { centers: [a, b] };
    case "steiner_tree": return { terminals: [a, b, ids[Math.floor(ids.length / 2)] ?? a] };
    case "common_neighbors": return { u: a, v: b };
    case "k_clique_communities": case "k_truss": return { k: 3 };
    case "modularity": return { communities: [ids] };
    case "random_walks": return { walk_length: 6, seed: 1 };
    case "is_isomorphic": return { other: rec.snapshot };
    case "earliest_arrival_times": return { source: a, start: 0 };
    case "earliest_arrival_path": return { source: a, target: b, start: 0 };
    case "shortest_temporal_distances": return { source: a };
    case "subgraph": return { nodes: [a, b] };
    case "ego_graph": return { n: a, radius: 1 };
    case "personalized_pagerank": return { personalization: { [a]: 1 } };
    case "spring_layout": return { seed: 1 };
    case "louvain_communities": case "leiden_communities": return name === "leiden_communities" ? { metric: "modularity" } : {};
    default: return {};
  }
}

const isNodeList = (x, ids) => Array.isArray(x) && x.every((v) => typeof v === "string" && ids.has(v));
const isGroups = (x, ids) => Array.isArray(x) && x.length > 0 && x.every((g) => isNodeList(g, ids));
const isNodeValues = (x, ids) => Array.isArray(x) && x.length > 0 && x.every((p) => Array.isArray(p) && p.length === 2 && ids.has(p[0]) && (typeof p[1] === "number" || typeof p[1] === "bigint"));
const isLayout = (x, ids) => Array.isArray(x) && x.length > 0 && x.every((p) => Array.isArray(p) && ids.has(p[0]) && Array.isArray(p[1]) && p[1].length === 2);
const isEdgeList = (x, ids) => Array.isArray(x) && x.length > 0 && x.every((p) => Array.isArray(p) && p.length >= 2 && ids.has(p[0]) && ids.has(p[1]));

const EDGE_RESULTS = /^(find_cycle|eulerian_circuit|eulerian_path|bridges|max_weight_matching|min_weight_matching|maximal_matching|minimum_spanning_forest|minimum_spanning_edges|maximum_spanning_edges|minimum_spanning_arborescence|bfs_edges|dominator_tree|k_truss|minimum_edge_cut|steiner_tree|truss_numbers|edge_betweenness_centrality)$/;

function visualize(name, result, rec) {
  const ids = new Set(content(rec).nodes.map((n) => n.id));
  const marks = emptyMarks(rec.version);
  marks.label = name;
  const asPath = /path|tsp|christofides|traveling|hamiltonian|walk|cycle|dijkstra/.test(name);
  let r = result;
  if (EDGE_RESULTS.test(name) && isEdgeList(r, ids)) {
    for (const e of r) {
      const key = edgeKey(e[0], e[1], rec.directed);
      marks.edges.add(key);
      if (e.length > 2 && typeof e[2] !== "object") marks.edgeLabels.set(key, fmt(e[2]));
    }
    return marks;
  }
  if (r && typeof r === "object" && !Array.isArray(r)) {
    if (r.scores) r = r.scores;
    else if (r.authorities) r = r.authorities;
    else if (r.communities) r = r.communities;
    else if (r.cells) r = r.cells.map(([, members]) => members);
    else if (r.partition) r = r.partition;
    else if (r.flows) {
      for (const [u, v, f] of r.flows) if (f > 0) { const key = edgeKey(u, v, rec.directed); marks.edges.add(key); marks.edgeLabels.set(key, `flow ${f}`); }
      marks.label = `${name}: value ${r.value}`;
      return marks;
    } else if (r.path) r = r.path;
    else if (r.nodes) r = r.nodes;
  }
  if (isLayout(r, ids)) {
    applyLayout(r);
    marks.label = `${name} applied to the canvas`;
  } else if (isNodeValues(r, ids)) {
    marks.values = new Map(r);
  } else if (asPath && isNodeList(r, ids)) {
    marks.path = r;
  } else if (asPath && Array.isArray(r) && r.length && Array.isArray(r[0]) && (isNodeList(r[0], ids) || isNodeList(r[0][1], ids))) {
    marks.path = isNodeList(r[0], ids) ? r[0] : r[0][1];
    marks.label = `${name}: first of ${r.length} shown`;
  } else if (isGroups(r, ids)) {
    marks.groups = r;
  } else if (isNodeList(r, ids)) {
    r.forEach((id) => marks.nodes.add(id));
  } else if (isEdgeList(r, ids)) {
    for (const e of r) {
      const key = edgeKey(e[0], e[1], rec.directed);
      marks.edges.add(key);
      if (e.length > 2 && typeof e[2] !== "object") marks.edgeLabels.set(key, fmt(e[2]));
    }
  } else {
    marks.label = "";
  }
  return marks;
}

function runAlgorithm() {
  showError("algorithm-error", null);
  const rec = viewed();
  const name = $("algorithm").value;
  let args;
  try {
    args = jsonInput($("algorithm-args").value, "Arguments") ?? {};
  } catch (e) {
    showError("algorithm-error", e);
    return;
  }
  try {
    const t0 = performance.now();
    const result = cg.run(rec.snapshot, name, args);
    const ms = performance.now() - t0;
    $("algorithm-time").textContent = `${ms.toFixed(1)} ms`;
    const out = [];
    const derived = result && typeof result === "object" && "digest" in result && "snapshot" in result;
    // The panel now shows this result: a derived graph it showed before can be released (unless
    // it is viewed or kept as a branch), and a new one belongs to the panel until the next run.
    S.resultDerived = derived ? result.snapshot : null;
    collectDerived(S.view?.derived?.snapshot ?? null);
    if (derived) {
      S.derived.add(result.snapshot);
      const view = () => {
        if (!S.derived.has(result.snapshot) && !S.byHandle.has(result.snapshot)) {
          return setStatus("That graph was released; run the algorithm again to view it.", true);
        }
        viewDerived(result, name);
        relayout(false);
      };
      out.push(h("p", {}, `Built a new graph: ${result.nodes} nodes, ${edgeCount(result)}.`),
        h("button", { type: "button", class: "primary", onclick: view }, "View it"));
    } else {
      S.marks = visualize(name, result, rec);
      render();
      if (isNodeValues(result?.scores ?? result, new Set(content(rec).nodes.map((n) => n.id)))) {
        const pairs = [...(result.scores ?? result)].sort((p, q) => compareValues(q[1], p[1])).slice(0, 15);
        out.push(h("table", {}, h("thead", {}, h("tr", {}, h("th", {}, "node"), h("th", {}, "value"))), h("tbody", {}, pairs.map(([id, v]) => h("tr", {}, h("td", {}, fieldText(id)), h("td", {}, fmt(v)))))));
      }
      out.push(h("pre", {}, truncate(formatPretty(result), 4000)));
    }
    const panel = $("algorithm-result");
    panel.dataset.version = rec.version;
    panel.classList.remove("stale");
    panel.replaceChildren(...out);
  } catch (e) {
    showError("algorithm-error", e);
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

function indexOverlay() {
  if (!S.index) return;
  S.marks = indexMarks();
  render();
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
  marks.ofIndex = true;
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

/** Builds the chosen index on the branch head. Only a finished one replaces the one before: after
 * a typo in the source that one goes on. */
function buildIndex() {
  showError("index-error", null);
  const rec = head();
  const kind = $("index-kind").value;
  const fields = { snapshot: rec.snapshot, kind };
  const [a] = pick();
  if (kind === "components") Object.assign(fields, { policy: $("index-policy").value, weak: rec.directed });
  let info;
  let source;
  try {
    // An empty field names no node, so it stands for the selected or the first one.
    const typed = $("index-source").value;
    source = typed === "" ? a : readText(typed, "Source node");
    if (kind === "shortest_paths") Object.assign(fields, { source, policy: $("index-policy").value });
    info = cg.call("index", fields);
  } catch (e) {
    showError("index-error", e, S.index ? `\nThe index from before is still active: ${indexName(S.index)}.` : "");
    return;
  }
  dropIndex();
  S.index = { ...info, kind, source, branch: S.branch };
  if (kind === "shortest_paths") $("index-source").value = fieldText(source);
  logIndex(`${indexName(S.index)}, built on “${rec.message}”`, info);
  renderIndexState();
  viewVersion(rec.version);
  indexOverlay();
  setStatus(`Index built on the head of “${S.branch}”. Commit, merge or revert on this branch to watch it update.`);
}

/** Moves the live index to `rec`, a new head of its branch. Returns what the status line has to add:
 * an index that cannot follow (its source node was removed, for example) stops. */
function advanceIndex(rec) {
  if (!S.index || S.index.branch !== S.branch) return "";
  try {
    const info = cg.call("index_at", { index: S.index.index, snapshot: rec.snapshot });
    cg.release([], [S.index.index]);
    S.index = { ...S.index, ...info };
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
  if (S.marks.ofIndex) S.marks = emptyMarks();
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
  if (request.changed) return setStatus(`${file.name} was not opened, because this graph changed while it was being read. Open it again to replace this graph.`, true);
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
  const keys = [...parallelEdges(u, v).keys()].map(fieldText);
  throw new Error(`enter the key of the edge${keys.length ? `: ${keys.join(", ")}` : ""}`);
}

/** The edge form on a multigraph, whose edges change one by one. */
function stageParallel(form, which, u, v) {
  if (which === "remove") return stage({ op: "remove_parallel_edge", u, v, key: parallelKey(form, "key", u, v) });
  const weight = parseWeight(field(form, "weight").value);
  const attrs = jsonInput(field(form, "attrs").value, "Attributes");
  if (which === "set") return stage(changeParallel(u, v, parallelKey(form, "key", u, v), () => ({ weight, ...(attrs === undefined ? {} : { attrs }) })));
  return stage({ op: "add_parallel_edge", u, v, key: field(form, "key").value === "" ? undefined : textOf(form, "key", "Key"), weight, attrs });
}

function setupForms() {
  for (const input of document.querySelectorAll("input[data-exact]")) keepLineBreaks(input);
  for (const name of ["u", "v"]) field($("form-edge"), name).addEventListener("input", renderParallel);
  const formError = (e) => setStatus(describe(e), true);
  const button = (event) => event.submitter?.name;
  $("form-node").addEventListener("submit", (event) => {
    event.preventDefault();
    const f = event.target;
    try {
      const id = textOf(f, "node", "ID");
      if (button(event) === "remove") stage({ op: "remove_node", id });
      else stage({ op: "add_node", id, attrs: jsonInput(field(f, "attrs").value, "Attributes") });
    } catch (e) { formError(e); }
  });
  $("form-edge").addEventListener("submit", (event) => {
    event.preventDefault();
    const f = event.target;
    try {
      const [u, v] = [textOf(f, "u", "From"), textOf(f, "v", "To")];
      const which = button(event);
      if (head().multigraph) stageParallel(f, which, u, v);
      else if (which === "remove") stage({ op: "remove_edge", u, v });
      else stage({ op: which === "set" ? "set_weight" : "add_edge", u, v, weight: parseWeight(field(f, "weight").value) });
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
        stage(changeParallel(u, v, parallelKey(f, "parallel", u, v), ({ attrs }) => {
          if (remove && !Object.hasOwn(attrs, key)) throw new Error(`the edge has no attribute ${fieldText(key)}`);
          // fromEntries: a "__proto__" key is an ordinary key.
          return { attrs: Object.fromEntries([...Object.entries(attrs).filter(([k]) => k !== key), ...(remove ? [] : [[key, value]])]) };
        }));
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
  field($("form-commit"), "discard").addEventListener("click", () => { S.pending = []; S.failedEdit = -1; renderPending(); render(); });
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
  $("branch").addEventListener("change", (event) => { S.branch = event.target.value; viewVersion(S.branches.get(S.branch)); renderBranches(); });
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
  $("clear-highlight").addEventListener("click", () => { S.marks = emptyMarks(); S.compare = null; S.selected = []; refreshView(); });
  $("show-weights").addEventListener("change", render);
  $("show-labels").addEventListener("change", render);
  $("query-examples").replaceChildren(...QUERIES.map(([title], i) => h("option", { value: i }, title)));
  const setQuery = (i) => { $("query-text").value = QUERIES[i][1]; $("query-params").value = QUERIES[i][2]; };
  $("query-examples").addEventListener("change", (event) => setQuery(Number(event.target.value)));
  setQuery(0);
  $("run-query").addEventListener("click", runQuery);
  const algorithms = $("algorithm");
  const rest = version.algorithms.filter((a) => !FEATURED.includes(a)).sort();
  algorithms.replaceChildren(
    h("optgroup", { label: "Featured" }, FEATURED.filter((a) => version.algorithms.includes(a)).map((a) => h("option", { value: a }, a))),
    h("optgroup", { label: `All ${version.algorithms.length} algorithms` }, rest.map((a) => h("option", { value: a }, a))),
  );
  const fill = () => { $("algorithm-args").value = JSON.stringify(template(algorithms.value)); };
  algorithms.addEventListener("change", fill);
  $("fill-args").addEventListener("click", fill);
  $("run-algorithm").addEventListener("click", runAlgorithm);
  $("build-index").addEventListener("click", buildIndex);
  $("drop-index").addEventListener("click", () => { dropIndex(); showError("index-error", null); render(); setStatus("Index stopped."); });
  setupForms();
  setupTabs();
  setupLog();
  setupCanvas();
  setupPickers();
  window.addEventListener("resize", () => renderLog());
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
    $("algorithm-args").value = JSON.stringify(template($("algorithm").value));
    window.chronograph = cg; // for exploration from the developer console
  } catch (e) {
    engine.textContent = `engine failed to load: ${e.message}`;
    engine.classList.add("failed");
    setStatus(`The WebAssembly engine could not be loaded (${e.message}). The playground needs a browser with WebAssembly and BigInt support.`, true);
  }
}

main();
