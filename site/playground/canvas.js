import { emptyMarks, pathEdges } from "./algorithms.js";
import { $, field, h, setStatus, svg } from "./dom.js";
import { StoppedError } from "./engine.js";
import { ARROW, edgeShape, freeAngle, freePlace, loopShape } from "./drawing.js";
import { compareValues, edgeKey, fieldText, formatNumber, formatValue, toNumber } from "./values.js";

const PALETTE = ["#2563eb", "#db2777", "#059669", "#d97706", "#7c3aed", "#0891b2", "#dc2626", "#65a30d", "#9333ea", "#0d9488", "#ea580c", "#4f46e5"];

/** The picture of the graph: layouts, drawing, and what pointer and keyboard do there. */
export function createCanvas(page) {
  const { S, viewed, isHeadView, marksOn, content } = page;

  /** Draws what is viewed, also if it has nodes that have not been drawn before. A view of the whole
   * graph is one of all that is drawn now, in the canvas as it is now. */
  function draw() {
    refit();
    const placed = placeNewNodes(model());
    render();
    reveal(S.transform.fits ? [...elements.nodes.keys()] : placed);
  }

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
   * node, unless there is a version that has one, or the graph on display does. The engine knows the versions,
   * so the place of a node that they have comes back when it has answered. */
  function forgetPlaces(ids) {
    const heads = [...S.branches.values()].map((version) => S.commits.get(version).snapshot);
    const shown = new Set(content(viewed()).nodes.map((n) => n.id));
    const { commits, positions } = S;
    const home = S.view.home?.positions;
    const taken = new Map(); // ID -> [places, place]
    for (const id of ids) {
      const from = [shown.has(id) ? undefined : positions, home].filter((places) => places?.has(id));
      if (from.length) taken.set(id, from.map((places) => [places, places.get(id)]));
      for (const places of from) places.delete(id);
    }
    if (!taken.size) return;
    page.act("Looking for the places of nodes", async () => {
      for (const [id, places] of taken) {
        for (const snapshot of heads) {
          if (S.commits !== commits) return; // another graph has come
          if (!(await page.engine.call("node_history", { snapshot, id })).length) continue;
          for (const [map, place] of places) if (!map.has(id)) map.set(id, place);
          break;
        }
      }
    }, { patient: true, quiet: true });
  }

  /** Shows the whole graph if one of these nodes is drawn outside the canvas. */
  function reveal(ids) {
    const { x, y, k } = S.transform;
    const { clientWidth, clientHeight } = $("canvas");
    const outside = (at, size) => at < 15 || at > size - 15;
    const hidden = ids.filter((id) => elements.nodes.has(id)).map((id) => S.positions.get(id));
    if (hidden.some((p) => outside(p.x * k + x, clientWidth) || outside(p.y * k + y, clientHeight))) fit();
  }

  /** The layout of the page for a graph. */
  async function layoutOf(rec) {
    if (rec.nodes === 0) return [];
    try {
      return await page.engine.run(rec.snapshot, rec.nodes <= 60 ? "kamada_kawai_layout" : "spring_layout", rec.nodes <= 60 ? { weighted: false } : { seed: 1, iterations: 120 });
    } catch (e) {
      if (e instanceof StoppedError) throw e;
      return page.engine.run(rec.snapshot, "circular_layout");
    }
  }

  /** Puts the viewed graph into the layout of the page. */
  function place(layout, animate) {
    // Without a node there is nothing to lay out, but the view may be that of another graph.
    if (!layout.length) return fit();
    if (S.marks.layout) S.marks = emptyMarks(S.marks.version); // the canvas has another layout now
    applyLayout(layout, animate);
  }

  let motion = null; // the layout that is being applied; `moved` if the user has moved the view since

  /** Moves the nodes to the places of a layout and shows the whole graph. What the user does meanwhile
   * comes later, so a node that is dragged stays there, and so does a view that is moved or zoomed. */
  function applyLayout(pairs, animate = true) {
    motion = null;
    const scale = 300 * Math.max(1, Math.sqrt(pairs.length / 30));
    const target = new Map(pairs.map(([id, [x, y]]) => [id, { x: x * scale, y: y * scale }]));
    if (!animate || matchMedia("(prefers-reduced-motion: reduce)").matches) {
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
      const { nodes: added, pairs } = page.staged();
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
      if (values && values.has(n.id)) said.push(formatNumber(values.get(n.id)));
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
        t.textContent = formatNumber(values.get(n.id));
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
      items.push(h("span", {}, `${marks.label}: ${formatNumber(least)}`, h("span", { class: "ramp", style: `background:linear-gradient(90deg,${colorRamp(0)},${colorRamp(0.5)},${colorRamp(1)})` }), formatNumber(most)));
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

  function worldPoint(event) {
    const rect = $("canvas").getBoundingClientRect();
    const { x, y, k } = S.transform;
    return { x: (event.clientX - rect.left - x) / k, y: (event.clientY - rect.top - y) / k };
  }

  function setupCanvas() {
    $("relayout").addEventListener("click", () => page.act("Computing the layout", async () => place(await layoutOf(viewed()), true)));
    $("zoom-in").addEventListener("click", () => zoom(1.25));
    $("zoom-out").addEventListener("click", () => zoom(0.8));
    $("fit").addEventListener("click", fit);
    $("clear-highlight").addEventListener("click", () => {
      S.marks = emptyMarks();
      if (S.index) S.index.marks = null; // it draws again when it has followed the next commit
      S.compare = null;
      S.selected = [];
      page.refreshView();
    });
    $("show-weights").addEventListener("change", render);
    $("show-labels").addEventListener("change", render);
    new ResizeObserver(refit).observe($("canvas"));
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
      const add = () => {
        const id = page.nextNodeId();
        S.positions.set(id, at);
        page.stage({ op: "add_node", id });
        setStatus(`Staged node ${id}. Select two nodes (shift-click) to fill in the edge form, then commit.`);
      };
      if (isHeadView()) return add();
      page.act("Showing the head", async () => {
        await page.viewVersion(S.branches.get(S.branch));
        add();
      });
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
      page.unfill(); // one node has no second end, which an edge selected before had
      page.fill(node, "node", a);
      page.fill(edge, "u", a);
      page.fill(attr, "node", a);
      page.fill(attr, "u", a);
      page.setAttrKind(b === undefined ? "node" : "edge");
    }
    if (b !== undefined) {
      page.fill(edge, "v", b);
      page.fill(attr, "v", b);
    }
    if (a !== undefined) {
      // The key and the attributes in the form were those of another edge.
      field(edge, "key").value = "";
      field(attr, "parallel").value = "";
      page.resetEdgeForm("");
    }
    render();
    page.renderInspector();
  }

  /** Ends a layout that is on its way, with every node in its place. */
  const finishMotion = () => motion?.finish();
  /** The nodes on the canvas: ID -> element and radius. */
  const drawn = () => elements.nodes;

  return { forgetPlaces, reveal, draw, layoutOf, place, applyLayout, render, setupCanvas, setSelection, finishMotion, drawn };
}
