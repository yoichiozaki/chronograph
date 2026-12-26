"use strict";

// `target` is the node whose shortest path is shown, `cursor` the one where the Tab key enters the graph.
const state = { data: null, scenario: 0, version: 0, target: null, cursor: null };
const $ = (id) => document.getElementById(id);
const SVG = "http://www.w3.org/2000/svg";

function el(tag, attrs = {}, text) {
  const e = document.createElementNS(SVG, tag);
  for (const [k, v] of Object.entries(attrs)) e.setAttribute(k, v);
  if (text !== undefined) e.textContent = text;
  return e;
}

function h(tag, attrs = {}, ...children) {
  const e = document.createElement(tag);
  for (const [k, v] of Object.entries(attrs)) {
    if (k === "class") e.className = v;
    else if (k.startsWith("on")) e.addEventListener(k.slice(2), v);
    else e.setAttribute(k, v);
  }
  for (const c of children) e.append(c instanceof Node ? c : document.createTextNode(String(c)));
  return e;
}

const fmt = (d) => (d === null || d === undefined ? "∞" : String(d));
const key = (u, v, directed) => (directed || u <= v ? `${u}\u0000${v}` : `${v}\u0000${u}`);

function versionsOf(sc) {
  return sc.baseline
    ? [{ ...sc.baseline, isBaseline: true }, ...sc.versions]
    : sc.versions.map((v, i) => ({ ...v, isBaseline: i === 0 }));
}

/** Shows a scenario from its first version. Its buttons stay in place from then on, and so does the
 * focus on them. */
function openScenario(i) {
  Object.assign(state, { scenario: i, version: 0, target: null, cursor: null });
  const sc = state.data.scenarios[i];
  $("versions").replaceChildren(...versionsOf(sc).map((v, j) => {
    const mode = v.index ? v.index.mode : "";
    const button = h(
      "button",
      { type: "button", onclick: () => { state.version = j; render(); } },
      h("span", { class: "vid" }, v.version_id), " ",
      h("span", { class: "msg" }, v.message || "(no message)"), " ",
      mode ? h("span", { class: `mode ${mode}` }, mode) : "",
    );
    if (v.parent_id) button.title = `parent ${v.parent_id}`;
    return h("li", {}, button);
  }));
  drawConnectivity(sc);
  render();
}

function render() {
  const sc = state.data.scenarios[state.scenario];
  const versions = versionsOf(sc);
  const ver = versions[state.version];
  [...$("versions").querySelectorAll("button")].forEach((button, i) => button.setAttribute("aria-current", String(i === state.version)));
  if (!ver.nodes.includes(state.target)) state.target = null;
  if (!ver.nodes.includes(state.cursor)) state.cursor = state.target ?? sc.source;
  const list = $("target");
  // New options would interrupt somebody who is typing in the list.
  if (list.dataset.nodes !== ver.nodes.join()) {
    list.replaceChildren(h("option", { value: "" }, "(choose a node)"), ...ver.nodes.map((n) => h("option", { value: n }, n)));
    list.dataset.nodes = ver.nodes.join();
  }
  list.value = state.target ?? "";
  drawGraph(sc, ver, versions[0]);
  drawPanel(sc, ver);
}

function choose(target) {
  state.target = target;
  if (target !== null) state.cursor = target;
  render();
}

function drawGraph(sc, ver, base) {
  const svg = $("graph");
  const focused = svg.contains(document.activeElement);
  svg.replaceChildren();
  const W = 1000, H = 720, pad = 50;
  const small = Object.keys(sc.positions).length <= 12;
  const P = (n) => { const p = sc.positions[n]; return [pad + p[0] * (W - 2 * pad), pad + p[1] * (H - 2 * pad)]; };
  const defs = el("defs");
  const radius = small ? 26 : 17;
  for (const [id, cls] of [["arrow", "edge"], ["arrow-added", "added"], ["arrow-path", "path"]]) {
    // Fixed-size arrowheads (user-space units) whose tip touches the target circle.
    const m = el("marker", { id, viewBox: "0 0 10 10", refX: 10 + radius / 1.4, refY: 5, markerWidth: 14, markerHeight: 14,
      markerUnits: "userSpaceOnUse", orient: "auto-start-reverse" });
    m.append(el("path", { d: "M 0 0 L 10 5 L 0 10 z", class: `arrowhead ${cls}` }));
    defs.append(m);
  }
  svg.append(defs);
  const cur = new Map(ver.edges.map(([u, v, w]) => [key(u, v, sc.directed), w]));
  const old = new Map(base.edges.map(([u, v, w]) => [key(u, v, sc.directed), w]));
  const pathEdges = new Set();
  const target = state.target && ver.index ? state.target : null;
  if (target) {
    const p = ver.index.paths[target];
    if (p) for (let i = 0; i + 1 < p.length; i++) pathEdges.add(key(p[i], p[i + 1], sc.directed));
  }
  const drawEdge = (u, v, w, cls) => {
    const [x1, y1] = P(u), [x2, y2] = P(v);
    const g = el("g", { class: `e ${cls}` });
    const line = el("line", { x1, y1, x2, y2 });
    if (sc.directed) {
      line.setAttribute("marker-end", cls.includes("path") ? "url(#arrow-path)" : cls.includes("added") ? "url(#arrow-added)" : "url(#arrow)");
    }
    g.append(line);
    if (small) g.append(el("text", { x: (x1 + x2) / 2, y: (y1 + y2) / 2 - 6, class: "w" }, String(w)));
    svg.append(g);
  };
  for (const [k, w] of old) {
    if (!cur.has(k)) { const [u, v] = k.split("\u0000"); drawEdge(u, v, w, "removed"); }
  }
  for (const [u, v, w] of ver.edges) {
    const k = key(u, v, sc.directed);
    const cls = [old.has(k) ? (old.get(k) !== w ? "reweighted" : "") : "added", pathEdges.has(k) ? "path" : ""].join(" ");
    drawEdge(u, v, w, cls);
  }
  const dist = ver.index ? ver.index.distances : {};
  const baseDist = base.index ? base.index.distances : {};
  for (const n of ver.nodes) {
    const [x, y] = P(n);
    const d = dist[n], b = baseDist[n];
    let cls = "same";
    if (ver !== base && !(n in baseDist)) cls = "new";
    else if (d !== b) cls = d !== null && (b === null || d < b) ? "better" : "worse";
    const reachable = d !== null && d !== undefined;
    const said = { better: ", shorter than in the baseline", worse: reachable ? ", longer than in the baseline" : "", new: ", new" }[cls] ?? "";
    const g = el("g", {
      class: `n ${cls} ${n === sc.source ? "source" : ""} ${n === state.target ? "target" : ""}`, "data-id": n, role: "option",
      "aria-selected": String(n === state.target), "aria-label": `${n}: ${reachable ? `distance ${fmt(d)}` : "unreachable"}${said}`,
      tabindex: n === state.cursor ? 0 : -1,
    });
    g.append(el("circle", { class: "ring", cx: x, cy: y, r: radius + 5 }));
    g.append(el("circle", { class: "dot", cx: x, cy: y, r: radius }));
    g.append(el("text", { x, y: y - (small ? 34 : 22), class: "label" }, n));
    g.append(el("text", { x, y: y + 5, class: "dist" }, fmt(d)));
    g.addEventListener("click", () => choose(n));
    svg.append(g);
  }
  // Drawing anew must not take the focus from the node that has it.
  if (focused) focusNode(state.cursor);
  const where = `version ${ver.version_id}${ver.index ? ` (${ver.index.mode})` : ""}`;
  const path = target && ver.index.paths[target];
  $("caption").textContent = !target
    ? `Distances from ${sc.source} in ${where}. Pick a node to show its shortest path.`
    : path ? `Path to ${target} in ${where}: ${path.join(" → ")} (distance ${fmt(dist[target])})` : `No path leads to ${target} in ${where}.`;
}

/** Moves the focus, and with it the place where the Tab key enters the graph, to a node. */
function focusNode(id) {
  state.cursor = id;
  for (const g of $("graph").querySelectorAll(".n")) {
    g.setAttribute("tabindex", g.dataset.id === id ? "0" : "-1");
    if (g.dataset.id === id) g.focus();
  }
}

/** The keys of the graph: the arrow keys go to the nearest node in their direction, Home and End to
 * the first and the last one of the list, Enter and Space pick, Escape picks none. */
function setupGraph() {
  const steps = { ArrowRight: [1, 0], ArrowLeft: [-1, 0], ArrowDown: [0, 1], ArrowUp: [0, -1] };
  $("graph").addEventListener("keydown", (event) => {
    const { id } = event.target.dataset;
    if (id === undefined || event.ctrlKey || event.metaKey || event.altKey) return;
    const { positions } = state.data.scenarios[state.scenario];
    const ids = [...$("graph").querySelectorAll(".n")].map((g) => g.dataset.id);
    const [dx, dy] = steps[event.key] ?? [0, 0];
    if (dx || dy) {
      const [x, y] = positions[id];
      const near = ids.map((n) => {
        const [a, b] = [positions[n][0] - x, positions[n][1] - y];
        return { n, along: a * dx + b * dy, aside: Math.abs(a * dy) + Math.abs(b * dx) };
      }).filter(({ along }) => along > 1e-9).sort((p, q) => p.along + 2 * p.aside - q.along - 2 * q.aside);
      if (near.length) focusNode(near[0].n);
    } else if (event.key === "Home") focusNode(ids[0]);
    else if (event.key === "End") focusNode(ids.at(-1));
    else if (event.key === "Enter" || event.key === " ") choose(id);
    else if (event.key === "Escape") choose(null);
    else return;
    event.preventDefault();
  });
}

function table(rows) {
  return h("table", {}, ...rows.map(([k, v]) => h("tr", {}, h("th", { scope: "row" }, k), h("td", {}, v))));
}

function drawPanel(sc, ver) {
  const panel = $("panel");
  panel.replaceChildren();
  panel.append(h("h2", {}, `${ver.version_id} — ${ver.message || "(no message)"}`));
  if (ver.index) {
    const st = ver.index.stats;
    panel.append(h("p", {}, "Index mode: ", h("span", { class: `mode ${ver.index.mode}` }, ver.index.mode),
      st.reason ? h("span", { class: "reason" }, ` — ${st.reason}`) : ""));
    panel.append(table([
      ["version steps", st.version_steps], ["changed edges", st.changed_edges], ["changed labels", st.changed_labels],
      ["scanned edges", st.scanned_edges], ["successful relaxations", st.successful_relaxations],
      ["heap pushes / pops", `${st.heap_pushes} / ${st.heap_pops}`], ["copied label blocks", st.copied_blocks],
    ]));
    if (ver.dynamic && ver.dynamic.stats.version_steps > 0) {
      const ds = ver.dynamic.stats;
      panel.append(h("p", {}, "Same update with policy=\"dynamic\": ",
        h("span", { class: `mode ${ver.dynamic.mode}` }, ver.dynamic.mode),
        ` — ${ds.scanned_edges} edges scanned, ${ds.changed_labels} labels changed, ${ds.invalidated_labels} invalidated`,
        ds.reason ? h("span", { class: "reason" }, ` — ${ds.reason}`) : ""));
    }
  }
  const dd = ver.distance_diff_from_baseline;
  if (dd) {
    const entries = Object.entries(dd);
    panel.append(h("h3", {}, `Distance changes vs baseline (${entries.length})`));
    panel.append(entries.length
      ? h("ul", { class: "changes" }, ...entries.slice(0, 60).map(([n, [a, b]]) => h("li", {}, `${n}: ${fmt(a)} → ${fmt(b)}`)))
      : h("p", { class: "muted" }, "none"));
  }
  const diff = ver.diff_from_parent || ver.diff_from_baseline;
  if (diff) {
    panel.append(h("h3", {}, ver.diff_from_parent ? "Structural diff vs parent" : "Structural diff vs baseline"));
    const rows = [];
    for (const [label, list] of [["added nodes", diff.added_nodes], ["removed nodes", diff.removed_nodes],
      ["added edges", diff.added_edges], ["removed edges", diff.removed_edges], ["weight changes", diff.weight_changes]]) {
      rows.push([label, list.length ? list.map((x) => (Array.isArray(x) ? `(${x.join(", ")})` : x)).join(" ") : "—"]);
    }
    panel.append(table(rows));
  }
  if (sc.sibling_diff && ver.isBaseline) {
    const d = sc.sibling_diff;
    panel.append(h("h3", {}, `Sibling diff ${d.from} → ${d.to}`));
    panel.append(table([
      ["removed edges", d.diff.removed_edges.map((x) => `(${x.join(", ")})`).join(" ") || "—"],
      ["added edges", d.diff.added_edges.map((x) => `(${x.join(", ")})`).join(" ") || "—"],
    ]));
  }
}

function drawConnectivity(sc) {
  const box = $("connectivity");
  box.replaceChildren();
  if (!sc.connectivity) return;
  box.append(h("h2", {}, "Connectivity across versions"));
  // On a phone the table scrolls in a box of its own, which the keyboard can reach.
  box.append(h("div", { class: "scroll", tabindex: 0, role: "region", "aria-label": "Connectivity across versions" }, h("table", { class: "wide" },
    h("tr", {}, ...["version", "message", "components", "r0c0 ~ r8c8", "mode", "unions", "reason"].map((t) => h("th", { scope: "col" }, t))),
    ...sc.connectivity.map((c) => h("tr", {},
      h("td", {}, c.version.version_id), h("td", {}, c.version.message), h("td", {}, c.components),
      h("td", {}, c.north_south_connected ? "connected" : "separate"),
      h("td", {}, h("span", { class: `mode ${c.mode}` }, c.mode)), h("td", {}, c.stats.unions), h("td", {}, c.stats.reason || "—"))))));
}

async function main() {
  const res = await fetch("data.json");
  state.data = await res.json();
  const sel = $("scenario");
  state.data.scenarios.forEach((sc, i) => sel.append(h("option", { value: i }, sc.title)));
  sel.addEventListener("change", () => openScenario(Number(sel.value)));
  $("target").addEventListener("change", () => choose($("target").value || null));
  setupGraph();
  $("provenance").textContent =
    `Data generated by ${state.data.generated_by} (source commit ${state.data.source_commit}, native module ` +
    `${state.data.native_module}, CPython ${state.data.python}) when this site was built.`;
  openScenario(0);
}

main().catch((err) => { $("caption").textContent = `Failed to load demo data: ${err}`; });
