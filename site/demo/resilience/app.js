// Resilience Lab viewer: renders data.json (written by examples/resilience_lab) as an interactive
// map and panels, and plays its replays (timeline.js, player.js). No dependencies; every number
// shown comes from the report.
import { watchFrames } from "../frames.js";
import { Player } from "./player.js";
import * as T from "./timeline.js";

(() => {
  const SVGNS = "http://www.w3.org/2000/svg";
  const KINDS = ["earthquake", "typhoon", "snow", "flood"];
  const KIND_LABEL = { earthquake: "Earthquake", typhoon: "Typhoon", snow: "Snow", flood: "Flood" };
  const BUCKETS = ["none", "≤0.5%", "≤1%", "≤2%", "≤5%", "≤10%", "≤20%", ">20%"];
  const TRUNK = new Set(["road", "fixed", "sea"]);
  const K = 100; // map units per degree of latitude
  const LAT0 = 46;
  const LON0 = 128;
  const COS = Math.cos((37.5 * Math.PI) / 180);
  const LABELS = ["Hokkaido", "Miyagi", "Tokyo", "Niigata", "Aichi", "Osaka", "Hiroshima", "Kochi", "Fukuoka", "Kagoshima", "Okinawa"];
  // The hub that stands for each region on the map (the annual figures are by hazard and region).
  const REGION_HUB = { Hokkaido: "Hokkaido", Tohoku: "Miyagi", Kanto: "Tokyo", Chubu: "Aichi", Kinki: "Osaka", Chugoku: "Hiroshima", Shikoku: "Ehime", Kyushu: "Fukuoka", Okinawa: "Okinawa" };
  const REGIONS = [...Object.keys(REGION_HUB), "Japan"];

  const $ = (id) => document.getElementById(id);
  const esc = (s) =>
    String(s).replace(/[&<>"']/g, (c) => ({ "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;", "'": "&#39;" })[c]);
  const fmt = (n, d = 0) =>
    n == null || Number.isNaN(n)
      ? "–"
      : Number(n).toLocaleString("en-US", { minimumFractionDigits: d, maximumFractionDigits: d });
  const pct = (x, d = 1) => (x == null ? "–" : `${(x * 100).toFixed(d)}%`);
  const signed = (x, d = 0) => `${x > 0 ? "+" : x < 0 ? "−" : "±"}${fmt(Math.abs(x), d)}`;
  const rad = (deg) => (deg * Math.PI) / 180;
  const laneKey = (u, v) => (u <= v ? `${u}|${v}` : `${v}|${u}`);

  function svg(tag, attrs, parent) {
    const e = document.createElementNS(SVGNS, tag);
    for (const [k, v] of Object.entries(attrs || {})) if (v != null) e.setAttribute(k, v);
    if (parent) parent.appendChild(e);
    return e;
  }

  function siteName(id) {
    if (id === "SRC") return "plants";
    if (id === "SINK") return "customers";
    const p = id.split(":");
    if (p[0] === "hub") return p[1];
    if (p[0] === "depot") return `${p[2]} (${p[1]})`;
    if (p[0] === "pt") return `${p[1]} point ${Number(p[2])}`;
    return id;
  }
  const laneName = (u, v) => `${siteName(u)} – ${siteName(v)}`;
  const kindLabel = (k) => ({ road: "expressway", fixed: "tunnel/bridge", sea: "sea route", feeder: "feeder", ring: "depot ring" })[k] || k;

  const TABS = ["replay", "events", "risk", "annual", "history", "plan", "families", "engine"];
  // Views with a time axis; the others show one still picture.
  const TIMED = new Set(["replay", "events", "history", "plan"]);
  const YEAR_NAME = { typical: "Typical year", bad: "Bad year", disaster: "Disaster year" };

  const S = { tab: "replay", scenario: null, event: null, quarter: 0, lane: null, project: null, kind: "all", sort: "loss", lossOnly: false, opener: null };
  let D, sites, siteIndex, lanes, laneIndex, events, eventById, quarterByVid, panel, map, player;
  let scenarios, planLanes, chapters;
  // What the player calls when the scene of the current view changes, and on every frame.
  const painters = {};

  // ------------------------------------------------------------------ loading

  document.addEventListener("DOMContentLoaded", () => {
    panel = $("panel");
    fetch("data.json", { cache: "no-cache" })
      .then((r) => {
        if (!r.ok) throw new Error(`data.json: HTTP ${r.status}`);
        return r.json();
      })
      .then(init)
      .catch((err) => {
        panel.innerHTML = `<div class="box"><h2>Could not load the report</h2><p>${esc(err.message)}</p>
          <p class="muted small">Generate it with <code>python scripts/resilience_data.py</code>.</p></div>`;
        $("provenance").textContent = "";
      });
  });

  function init(data) {
    D = data;
    sites = D.geo.sites.map((r, i) => ({ i, id: r[0], kind: r[1], pref: r[2], lat: r[3], lon: r[4], demand: r[5], present: !!r[6] }));
    siteIndex = new Map(sites.map((s) => [s.id, s]));
    lanes = D.geo.lanes.map((l, i) => ({ ...l, i, present: l.capacity != null }));
    laneIndex = new Map(lanes.map((l) => [laneKey(l.u, l.v), l]));
    const c = Object.fromEntries(D.events.columns.map((n, i) => [n, i]));
    events = D.events.rows.map((r) => ({
      id: r[c.id], kind: r[c.kind], label: r[c.label], severity: r[c.severity], fp: r[c.footprint],
      unserved: r[c.unserved], isolated: r[c.isolated], lead: r[c.lead_mean], within: r[c.within_day],
      failed: r[c.failed], degraded: r[c.degraded], outages: r[c.outages], isoPoints: r[c.isolated_points],
      localFailed: r[c.local_failed], localDegraded: r[c.local_degraded], after: r[c.unserved_after], cached: !!r[c.cached],
      lost: r[c.lost], lostAfter: r[c.lost_after], shortDays: r[c.short_days],
    }));
    eventById = new Map(events.map((e) => [e.id, e]));
    quarterByVid = new Map(D.quarters.map((q) => [q.version_id, q.label]));
    S.event = [...events].sort((a, b) => b.unserved - a.unserved || a.id - b.id)[0].id;
    S.quarter = D.quarters.length - 1;
    // Lanes only the network with the plan has: the new ones of its projects.
    const chosen = new Set(D.plan.portfolio);
    planLanes = D.plan.projects.filter((p) => chosen.has(p.id)).flatMap((p) => p.lanes).map(([u, v]) => laneIndex.get(laneKey(u, v))).filter((l) => l && !l.present);
    scenarios = [
      ...D.replay.featured.map((id) => ({ id: eventById.get(id).kind, event: id, name: KIND_LABEL[eventById.get(id).kind] })),
      ...D.replay.years.map((y) => ({ id: y.id, year: y, name: YEAR_NAME[y.id] ?? y.id })),
    ];
    S.scenario = scenarios[0]?.id;
    map = createMap();
    player = new Player(D, map, {
      paint(scene) {
        painters[S.tab]?.(scene);
        if (S.lane != null) lanes[S.lane].el.classList.add("selected");
      },
      frame: showLive,
    });
    map.onView = () => player.render();
    window.lab = { player }; // for the browser checks (tests/site)
    renderFacts();
    renderProvenance();
    for (const b of document.querySelectorAll("#tabs button")) b.addEventListener("click", () => go(b.dataset.tab));
    $("tabs").addEventListener("keydown", (e) => {
      const tabs = [...document.querySelectorAll("#tabs button")];
      const i = tabs.findIndex((b) => b.dataset.tab === S.tab), n = tabs.length;
      const next = tabs[{ ArrowRight: (i + 1) % n, ArrowLeft: (i + n - 1) % n, Home: 0, End: n - 1 }[e.key]];
      if (!next) return;
      e.preventDefault();
      next.focus();
      go(next.dataset.tab);
    });
    window.addEventListener("hashchange", () => route(location.hash));
    route(location.hash);
  }

  // Hash routes: #replay/<scenario>, #events/<id>, #risk, #annual, #history/<quarter index>, #plan, #plan/<project>, #families, #engine.
  function route(hash) {
    const [tab, arg] = hash.replace(/^#/, "").split("/");
    if (tab === "replay" && scenarios.some((s) => s.id === arg)) S.scenario = arg;
    if (tab === "events" && arg != null && eventById.has(Number(arg))) {
      S.event = Number(arg);
      // A link to an event shows that event: drop the filters that would hide it.
      const e = eventById.get(S.event);
      if (!passesKind(e)) S.kind = "all";
      if (!passesLoss(e)) S.lossOnly = false;
    }
    if (tab === "history" && arg != null && D.quarters[Number(arg)]) S.quarter = Number(arg);
    if (tab === "plan") S.project = arg && D.plan.projects.some((p) => p.id === arg) ? arg : null;
    show(TABS.includes(tab) ? tab : "replay");
  }

  function go(tab, arg) {
    const hash = `#${tab}${arg != null ? `/${arg}` : ""}`;
    if (location.hash !== hash) history.replaceState(null, "", hash);
    route(hash);
  }

  function show(tab) {
    S.tab = tab;
    for (const b of document.querySelectorAll("#tabs button")) {
      b.setAttribute("aria-selected", String(b.dataset.tab === tab));
      b.tabIndex = b.dataset.tab === tab ? 0 : -1;
    }
    panel.setAttribute("aria-labelledby", `tab-${tab}`);
    if (!TIMED.has(tab)) player.unload();
    if (tab !== "events" && tab !== "replay") map.home();
    renew({ replay: renderReplay, risk: renderRisk, annual: renderAnnual, events: renderEvents, history: renderHistory, plan: renderPlan, families: renderFamilies, engine: renderEngine }[tab]);
    if (S.lane != null) map.inspect(lanes[S.lane]);
  }

  // Replaces the content of the panel. If the focus was on a control in it, it goes to the same control
  // of the new content (by its ID or its data-* attributes) or, if there is none, to the heading.
  function renew(render, options) {
    const focused = panel.contains(document.activeElement) ? document.activeElement : null;
    render();
    watchFrames(panel);
    if (!focused || panel.contains(focused)) return;
    const address = focused.id ? `#${CSS.escape(focused.id)}` : Object.entries(focused.dataset).map(([k, v]) => `[data-${k}="${CSS.escape(v)}"]`).join("");
    const next = (address && panel.querySelector(address)) || panel.querySelector("h2");
    if (next.tagName === "H2") next.tabIndex = -1;
    next.focus(options);
  }

  // ------------------------------------------------------------------ header and footer

  function renderFacts() {
    const n = D.network, a = D.annual;
    $("facts").innerHTML = [
      `<b>${fmt(n.delivery_points)}</b> delivery points`,
      `<b>${fmt(n.lanes)}</b> lanes`,
      `<b>${fmt(n.demand)}</b> pallets a day`,
      `<b>${fmt(D.risk.events)}</b> simulated disasters`,
      `<b>${fmt(a.before.eal)} → ${fmt(a.after.eal)}</b> pallet-days lost a year with the plan`,
      `<b>${fmt(D.engine.snapshots)}</b> network versions`,
      "synthetic data: only the geography is real",
    ].map((x) => `<li>${x}</li>`).join("");
  }

  function renderProvenance() {
    const m = D.meta, p = D.provenance || {};
    const commit = p.commit ? ` at commit <a href="https://github.com/yoichiozaki/chronograph/commit/${esc(p.commit)}"><code>${esc(p.commit)}</code></a>` : "";
    const where = p.platform ? ` on ${esc(p.platform)}${p.python ? ` (CPython ${esc(p.python)})` : ""}` : "";
    $("provenance").innerHTML = `Report computed by <a href="https://github.com/yoichiozaki/chronograph/tree/main/examples/resilience_lab"><code>examples/resilience_lab</code></a>
      with Chronograph ${esc(m.chronograph)}${commit}${where} in ${fmt(m.seconds, 1)} s
      (seed ${esc(m.params.seed)}, ${fmt(m.params.events)} events). Synthetic data; see
      <a href="../../docs/resilience-lab.html">how it works</a>.`;
  }

  // ------------------------------------------------------------------ map

  function createMap() {
    const root = $("map");
    const inset = D.geo.inset;
    const production = D.geo.production;
    for (const s of sites) {
      const lat = s.lat + (s.pref === "Okinawa" ? inset[0] : 0);
      const lon = s.lon + (s.pref === "Okinawa" ? inset[1] : 0);
      s.x = (lon - LON0) * COS * K;
      s.y = (LAT0 - lat) * K;
    }
    const xs = sites.map((s) => s.x), ys = sites.map((s) => s.y);
    const pad = 40;
    const home = { x: Math.min(...xs) - pad, y: Math.min(...ys) - pad, w: 0, h: 0 };
    home.w = Math.max(...xs) + pad - home.x;
    home.h = Math.max(...ys) + pad + 24 - home.y; // room for the label of the inset
    let vb = { ...home };
    let flight = 0, flown = false;
    const api = {};
    let tags = [], tagZoom = 0;
    const setView = () => {
      root.setAttribute("viewBox", `${vb.x} ${vb.y} ${vb.w} ${vb.h}`);
      root.style.setProperty("--zs", (vb.w / home.w).toFixed(4));
      if (tags.length && Math.abs(vb.w - tagZoom) > 0.02 * tagZoom) placeTags();
      api.onView?.();
    };
    // The visitor takes the view over: no flight goes on, and leaving the event does not reset it.
    const steer = () => (cancelAnimationFrame(flight), (flown = false));
    setView();

    const defs = svg("defs", {}, root);
    const oki = sites.filter((s) => s.pref === "Okinawa");
    const ib = {
      x: Math.min(...oki.map((s) => s.x)) - 34, y: Math.min(...oki.map((s) => s.y)) - 34,
      x1: Math.max(...oki.map((s) => s.x)) + 34, y1: Math.max(...oki.map((s) => s.y)) + 34,
    };
    const insetRect = { x: ib.x, y: ib.y, width: ib.x1 - ib.x, height: ib.y1 - ib.y };
    svg("rect", insetRect, svg("clipPath", { id: "inset-clip" }, defs));
    const mask = svg("mask", { id: "inset-mask", maskUnits: "userSpaceOnUse", x: -1e5, y: -1e5, width: 2e5, height: 2e5 }, defs);
    svg("rect", { x: -1e5, y: -1e5, width: 2e5, height: 2e5, fill: "white" }, mask);
    svg("rect", { ...insetRect, fill: "black" }, mask);

    const gHull = svg("g", {}, root);
    const byPref = new Map();
    for (const s of sites) (byPref.get(s.pref) || byPref.set(s.pref, []).get(s.pref)).push([s.x, s.y]);
    const hulls = new Map();
    for (const [pref, pts] of byPref) {
      const hull = convexHull(pts);
      if (hull.length >= 3) hulls.set(pref, svg("polygon", { class: "hull", points: hull.map((p) => p.join(",")).join(" ") }, gHull));
    }
    svg("rect", { ...insetRect, class: "inset-frame", rx: 8 }, root);
    svg("text", { class: "inset-label", x: ib.x + 4, y: ib.y1 + 24, "font-size": 26 }, root).textContent = "inset, not in place";
    const gFoot = svg("g", { mask: "url(#inset-mask)" }, root);
    const gFootInset = svg("g", { "clip-path": "url(#inset-clip)" }, root);
    const gBubble = svg("g", {}, root);
    const gLane = svg("g", {}, root);
    const gHit = svg("g", {}, root);
    const gSite = svg("g", {}, root);
    const gMark = svg("g", {}, root);
    const gLabel = svg("g", {}, root);
    const gTag = svg("g", {}, root);

    for (const l of lanes) {
      const a = siteIndex.get(l.u), b = siteIndex.get(l.v);
      const geom = { x1: a.x, y1: a.y, x2: b.x, y2: b.y };
      l.base = `lane ${l.kind}${l.present ? "" : " absent"}`;
      l.el = svg("line", { ...geom, class: l.base }, gLane);
      l.hit = svg("line", { ...geom, class: `lane hit${l.present ? "" : " absent"}`, "data-lane": l.i }, gHit);
    }
    const radius = { point: 4.2, depot: 6.5, hub: 9.5 };
    for (const kind of ["point", "depot", "hub"]) {
      for (const s of sites) {
        if (s.kind !== kind) continue;
        s.base = `site ${kind}${s.present ? "" : " absent"}${production[s.id] ? " plant" : ""}`;
        s.el = svg("circle", { cx: s.x, cy: s.y, r: radius[kind], class: s.base, "data-site": s.i }, gSite);
      }
    }
    for (const name of LABELS) {
      const s = siteIndex.get(`hub:${name}`);
      if (s) svg("text", { class: "map-label", x: s.x + 13, y: s.y - 12, "font-size": 30, "stroke-width": 8 }, gLabel).textContent = name;
    }

    // tooltip and selection
    const tip = $("tooltip");
    const wrap = root.parentElement;
    const tipFor = (t) => {
      if (t.dataset.lane != null) return laneTip(lanes[Number(t.dataset.lane)]);
      if (t.dataset.site != null) return siteTip(sites[Number(t.dataset.site)]);
      if (t.dataset.tip) return t.dataset.tip;
      return null;
    };
    root.addEventListener("pointermove", (e) => {
      if (drag) return;
      const html = tipFor(e.target);
      if (!html) return void (tip.hidden = true);
      tip.innerHTML = html;
      tip.hidden = false;
      const box = wrap.getBoundingClientRect();
      const x = e.clientX - box.left, y = e.clientY - box.top;
      tip.style.left = `${Math.min(x + 14, box.width - tip.offsetWidth - 8)}px`;
      tip.style.top = `${y + 16 + tip.offsetHeight > box.height ? y - tip.offsetHeight - 10 : y + 16}px`;
    });
    root.addEventListener("pointerleave", () => (tip.hidden = true));
    root.addEventListener("click", (e) => {
      if (moved) return;
      const t = e.target;
      if (t.dataset.lane != null) selectLane(Number(t.dataset.lane));
    });

    // zoom (buttons, Ctrl/⌘ + wheel or pinch, double click) and pan (drag)
    const toSvg = (cx, cy) => {
      const m = root.getScreenCTM().inverse();
      return { x: m.a * cx + m.c * cy + m.e, y: m.b * cx + m.d * cy + m.f };
    };
    const zoomAt = (p, f) => {
      steer();
      const w = Math.min(home.w, Math.max(home.w / 16, vb.w * f));
      const k = w / vb.w;
      vb = { x: p.x - (p.x - vb.x) * k, y: p.y - (p.y - vb.y) * k, w, h: vb.h * k };
      setView();
    };
    const centre = () => ({ x: vb.x + vb.w / 2, y: vb.y + vb.h / 2 });
    $("zoom-in").addEventListener("click", () => zoomAt(centre(), 1 / 1.5));
    $("zoom-out").addEventListener("click", () => zoomAt(centre(), 1.5));
    $("zoom-reset").addEventListener("click", () => fly(null));
    root.addEventListener(
      "wheel",
      (e) => {
        if (!e.ctrlKey && !e.metaKey) return;
        e.preventDefault();
        zoomAt(toSvg(e.clientX, e.clientY), Math.exp(e.deltaY * 0.004));
      },
      { passive: false },
    );
    root.addEventListener("dblclick", (e) => zoomAt(toSvg(e.clientX, e.clientY), 1 / 1.8));
    let drag = null, moved = false;
    root.addEventListener("pointerdown", (e) => {
      if (e.button !== 0) return;
      drag = { x: e.clientX, y: e.clientY, vb: { ...vb }, id: e.pointerId };
      moved = false;
    });
    root.addEventListener("pointermove", (e) => {
      if (!drag) return;
      const dx = e.clientX - drag.x, dy = e.clientY - drag.y;
      if (!moved && Math.hypot(dx, dy) < 4) return;
      if (!moved) root.setPointerCapture(drag.id), root.classList.add("dragging"), (tip.hidden = true), steer();
      moved = true;
      const scale = drag.vb.w / root.clientWidth;
      const s = Math.max(scale, drag.vb.h / root.clientHeight);
      vb = { ...drag.vb, x: drag.vb.x - dx * s, y: drag.vb.y - dy * s };
      setView();
    });
    const end = () => {
      drag = null;
      root.classList.remove("dragging");
      setTimeout(() => (moved = false), 0);
    };
    root.addEventListener("pointerup", end);
    root.addEventListener("pointercancel", end);

    function project(lat, lon, shift) {
      return [(lon + (shift ? inset[1] : 0) - LON0) * COS * K, (LAT0 - lat - (shift ? inset[0] : 0)) * K];
    }

    const boxOf = (xy) => {
      const xs = xy.map((p) => p[0]), ys = xy.map((p) => p[1]), pad = 70;
      let w = Math.max(Math.max(...xs) - Math.min(...xs) + 2 * pad, home.w / 12);
      let h = Math.max(Math.max(...ys) - Math.min(...ys) + 2 * pad, home.h / 12);
      if (w / h > home.w / home.h) h = (w * home.h) / home.w;
      else w = (h * home.w) / home.h;
      if (w > 0.7 * home.w) return { ...home };
      return { x: (Math.min(...xs) + Math.max(...xs)) / 2 - w / 2, y: (Math.min(...ys) + Math.max(...ys)) / 2 - h / 2, w, h };
    };
    // Moves the view to map points [x, y] (with a margin, at most 12× zoom, aspect kept), or to the
    // whole map for null and for points that span most of it.
    function fly(xy) {
      cancelAnimationFrame(flight);
      const to = xy?.length ? boxOf(xy) : { ...home }, from = { ...vb };
      flown = to.w < home.w;
      if (matchMedia("(prefers-reduced-motion: reduce)").matches) return void ((vb = to), setView());
      const start = performance.now();
      const frame = (now) => {
        const t = Math.min(1, Math.max(0, (now - start) / 750)), s = t < 0.5 ? 2 * t * t : 1 - (2 - 2 * t) ** 2 / 2;
        vb = Object.fromEntries(["x", "y", "w", "h"].map((k) => [k, from[k] + (to[k] - from[k]) * s]));
        setView();
        if (t < 1) flight = requestAnimationFrame(frame);
      };
      flight = requestAnimationFrame(frame);
    }

    // Figures next to their sites, moved aside (with a line to the site) where they would overlap.
    function placeTags() {
      gTag.replaceChildren();
      tagZoom = vb.w;
      const k = 0.1 + (0.9 * vb.w) / home.w; // as in app.css
      const box = (x, y, chars, size) => ({ x0: x - chars * size * 0.31, x1: x + chars * size * 0.31, y0: y - size * 0.82, y1: y + size * 0.18 });
      const taken = LABELS.map((name) => [name, siteIndex.get(`hub:${name}`)]).filter(([, s]) => s)
        .map(([name, s]) => box(s.x + 13 + name.length * 30 * k * 0.27, s.y - 12, name.length * 0.87, 30 * k));
      const free = (b) => taken.every((t) => b.x1 < t.x0 || b.x0 > t.x1 || b.y1 < t.y0 || b.y0 > t.y1);
      const size = 34 * k;
      for (const [s, words, cls = ""] of tags) {
        const w = words.length * size * 0.66;
        const spots = [[0, 1.3], [0.75, 0.4], [-0.75, 0.4], [0, 2.4], [0.9, 1.5], [-0.9, 1.5], [0, -0.6], [1.2, 2.6], [-1.2, 2.6], [0, 3.6], [1.4, -0.6], [-1.4, -0.6], [1.6, 3.7], [-1.6, 3.7], [0, 4.8]];
        const [dx, dy] = spots.find(([a, b]) => free(box(s.x + a * w, s.y + b * size, words.length, size))) ?? spots[0];
        const x = s.x + dx * w, y = s.y + dy * size;
        taken.push(box(x, y, words.length, size));
        if (Math.abs(dx) > 0.8 || dy > 1.3 || dy < 0) svg("line", { class: `leader ${cls}`, x1: s.x, y1: s.y, x2: x, y2: y - size * 0.35 }, gTag);
        svg("text", { class: `tag ${cls}`, x, y, "text-anchor": "middle" }, gTag).textContent = words;
      }
    }

    return Object.assign(api, {
      root,
      insetBox: insetRect,
      project,
      fly,
      // Back to the whole map after an event's close-up (a view the visitor chose stays).
      home() {
        if (flown) fly(null);
      },
      ends: (i) => {
        const a = siteIndex.get(lanes[i].u), b = siteIndex.get(lanes[i].v);
        return [[a.x, a.y], [b.x, b.y]];
      },
      // Map units to pixels of the map's box: scale and offsets (as preserveAspectRatio does).
      view() {
        const { width: w, height: h } = root.getBoundingClientRect();
        const k = Math.min(w / vb.w, h / vb.h);
        return { k, x: (w - vb.w * k) / 2 - vb.x * k, y: (h - vb.h * k) / 2 - vb.y * k };
      },
      tint(pref, share, colour = "var(--iso)") {
        const hull = hulls.get(pref);
        if (hull) hull.style.fill = `color-mix(in srgb, ${colour} ${Math.round(14 + 56 * Math.min(1, share))}%, transparent)`;
      },
      tags(list) {
        tags = list;
        placeTags();
      },
      reset() {
        for (const l of lanes) {
          l.el.setAttribute("class", l.base);
          l.el.removeAttribute("style");
          l.hit.setAttribute("class", `lane hit${l.present ? "" : " absent"}`);
        }
        for (const s of sites) s.el.setAttribute("class", s.base);
        gFoot.replaceChildren();
        gFootInset.replaceChildren();
        gBubble.replaceChildren();
        gMark.replaceChildren();
        gTag.replaceChildren();
        tags = [];
        for (const hull of hulls.values()) hull.style.fill = "";
        root.classList.remove("dim", "show-absent", "live");
      },
      lane(l, cls) {
        l.el.classList.add(cls);
        if (!l.present) l.hit.classList.remove("absent");
      },
      laneStyle(l, style) {
        Object.assign(l.el.style, style);
      },
      site(s, cls) {
        s.el.classList.add(cls);
        if (!s.present) s.el.classList.remove("absent");
      },
      cross(s, tip) {
        const t = svg("text", { x: s.x, y: s.y, class: "xmark", "text-anchor": "middle", "dominant-baseline": "central", "font-size": 30, "data-tip": tip }, gMark);
        t.textContent = "✕";
      },
      ring(s, tip) {
        svg("circle", { cx: s.x, cy: s.y, r: 14, class: "ring", "data-tip": tip }, gMark);
      },
      bubble(s, r, tip) {
        svg("circle", { cx: s.x, cy: s.y, r, class: "bubble", "data-tip": tip }, gBubble);
      },
      footprint(fp, kind, tip) {
        const pts = footprintPolygon(fp);
        for (const [g, shift] of [[gFoot, false], [gFootInset, true]]) {
          const d = pts.map(([lat, lon]) => project(lat, lon, shift).join(",")).join(" ");
          svg("polygon", { points: d, class: `footprint ${kind}`, "data-tip": tip }, g);
        }
      },
      dim(on) {
        root.classList.toggle("dim", on);
      },
      showAbsent(on) {
        root.classList.toggle("show-absent", on);
      },
      footprintXY: (fp) => footprintPolygon(fp).map(([lat, lon]) => project(lat, lon, false)),
      legend(items) {
        // items: [css colour, text, shape] with shape "line" (default), "dash", "dot", "area" or a glyph
        $("legend").innerHTML = items
          .map(([color, text, shape = "line"]) => {
            const mark = ["line", "dash", "dot", "area"].includes(shape)
              ? `<i class="${shape === "line" ? "" : shape}" style="color:${color}"></i>`
              : `<b class="glyph" style="color:${color}">${esc(shape)}</b>`;
            return `<span>${mark}${esc(text)}</span>`;
          })
          .join("");
      },
      inspect: (l) => inspectLane(l),
    });
  }

  function convexHull(points) {
    const pts = [...points].sort((a, b) => a[0] - b[0] || a[1] - b[1]);
    if (pts.length < 3) return pts;
    const cross = (o, a, b) => (a[0] - o[0]) * (b[1] - o[1]) - (a[1] - o[1]) * (b[0] - o[0]);
    const lower = [], upper = [];
    for (const p of pts) {
      while (lower.length >= 2 && cross(lower[lower.length - 2], lower[lower.length - 1], p) <= 0) lower.pop();
      lower.push(p);
    }
    for (const p of pts.reverse()) {
      while (upper.length >= 2 && cross(upper[upper.length - 2], upper[upper.length - 1], p) <= 0) upper.pop();
      upper.push(p);
    }
    return lower.slice(0, -1).concat(upper.slice(0, -1));
  }

  // Footprint outline in true coordinates: a circle, or a band (capsule) around a segment.
  function footprintPolygon(fp) {
    const [shape, lat, lon, r, lat2, lon2] = fp;
    const out = [];
    if (shape === "circle") {
      for (let i = 0; i < 72; i++) {
        const t = (i / 72) * 2 * Math.PI;
        out.push([lat + (r / 110.57) * Math.sin(t), lon + (r / (111.32 * Math.cos(rad(lat)))) * Math.cos(t)]);
      }
      return out;
    }
    const k = 111.32 * Math.cos(rad((lat + lat2) / 2));
    const ax = lon * k, ay = lat * 110.57, bx = lon2 * k, by = lat2 * 110.57;
    const ang = Math.atan2(by - ay, bx - ax);
    for (const [cx, cy, from] of [[bx, by, ang - Math.PI / 2], [ax, ay, ang + Math.PI / 2]]) {
      for (let i = 0; i <= 30; i++) {
        const t = from + (Math.PI * i) / 30;
        out.push([(cy + r * Math.sin(t)) / 110.57, (cx + r * Math.cos(t)) / k]);
      }
    }
    return out;
  }

  function laneTip(l) {
    const crit = l.critical[0] ? `<br>in every minimum cut of ${T.plural(l.critical[0], "event")}` : "";
    const cap = l.present ? `${fmt(l.capacity)} pallets/day · ${fmt(l.minutes)} min` : "not in the current network";
    return `<b>${esc(laneName(l.u, l.v))}</b><br>${esc(kindLabel(l.kind))} · ${cap}${crit}<br><span style="opacity:.75">click for history</span>`;
  }

  function siteTip(s) {
    const prod = D.geo.production[s.id];
    const kind = s.kind === "point" ? `delivery point · ${fmt(s.demand)} pallets/day` : s.kind === "hub" ? "regional hub" : "depot";
    return `<b>${esc(siteName(s.id))}</b><br>${kind}${prod ? `<br>plant: ${fmt(prod)} pallets/day` : ""}${s.present ? "" : "<br>closed in the current network"}`;
  }

  function selectLane(i) {
    if (S.lane != null) lanes[S.lane].el.classList.remove("selected");
    S.lane = i;
    S.opener = document.activeElement;
    lanes[i].el.classList.add("selected");
    inspectLane(lanes[i]);
  }

  function inspectLane(l) {
    const box = $("lane-box");
    l.el.classList.add("selected");
    const hist = l.history
      .map(([vid, a, b]) => {
        const when = quarterByVid.get(vid) || vid;
        const what = a == null ? `opened at ${fmt(b)}` : b == null ? `closed (was ${fmt(a)})` : `${fmt(a)} → ${fmt(b)}`;
        return `<tr><td>${esc(when)}</td><td class="mono">${esc(vid)}</td><td class="num">${what}</td></tr>`;
      })
      .join("");
    box.hidden = false;
    box.innerHTML = `<div class="box"><button class="close" aria-label="Close" id="lane-close">×</button>
      <h3>${esc(laneName(l.u, l.v))} <span class="chip">${esc(kindLabel(l.kind))}</span></h3>
      <div class="stats">
        <div class="stat"><b>${l.present ? fmt(l.capacity) : "–"}</b><span>capacity, pallets/day</span></div>
        <div class="stat"><b>${l.present ? fmt(l.minutes) : "–"}</b><span>transit, minutes</span></div>
        <div class="stat"><b>${fmt(l.critical[0])}</b><span>events where it is in every min cut</span></div>
        <div class="stat"><b>${fmt(l.critical[1], 2)}</b><span>expected shortfall attributed</span></div>
      </div>
      <p class="muted small">Capacity history from <code>Snapshot.edge_history</code> along the main line:</p>
      <div class="wide"><table><thead><tr><th>Version</th><th>ID</th><th class="num">Capacity</th></tr></thead><tbody>${hist || '<tr><td colspan="3" class="muted">never changed</td></tr>'}</tbody></table></div></div>`;
    watchFrames(box);
    $("lane-close").addEventListener("click", () => {
      l.el.classList.remove("selected");
      S.lane = null;
      box.hidden = true;
      // Back to where the box was opened; in the meantime the panel may have been drawn anew.
      const { opener } = S, lane = opener?.dataset?.lane;
      const back = opener?.isConnected ? opener : lane != null && panel.querySelector(`a[data-lane="${lane}"]`);
      (back || $("zoom-reset")).focus();
    });
  }

  // ------------------------------------------------------------------ small components

  const stat = (value, label, sub) =>
    `<div class="stat"><b>${value}</b><span>${esc(label)}${sub ? ` · ${esc(sub)}` : ""}</span></div>`;

  function histogram(series, labels) {
    const W = 440, H = 120, top = 16, n = series[0].values.length, bw = (W - 8) / n;
    const max = Math.max(1, ...series.flatMap((s) => s.values));
    let out = `<svg class="chart" viewBox="0 0 ${W} ${H + top + 34}" role="img" aria-label="Histogram">`;
    out += `<line class="axis" x1="4" x2="${W - 4}" y1="${H + top}" y2="${H + top}"/>`;
    for (let i = 0; i < n; i++) {
      const w = (bw - 8) / series.length;
      series.forEach((s, j) => {
        const v = s.values[i];
        const h = v ? Math.max(1.5, Math.sqrt(v / max) * H) : 0;
        const x = 8 + i * bw + j * w;
        out += `<rect class="bar ${s.cls || ""}" x="${x}" y="${H + top - h}" width="${w - 1}" height="${h}"><title>${esc(s.name)}: ${T.plural(v, "event")} (${labels[i]})</title></rect>`;
        out += `<text class="val" x="${x + w / 2}" y="${H + top - h - 3}" text-anchor="middle">${v ? fmt(v) : ""}</text>`;
      });
      out += `<text x="${8 + i * bw + (bw - 8) / 2}" y="${H + top + 14}" text-anchor="middle">${esc(labels[i])}</text>`;
    }
    out += `<text x="${W / 2}" y="${H + top + 31}" text-anchor="middle">unserved demand as a share of the total (bar height ∝ √events)</text></svg>`;
    return out;
  }

  // Share of events whose loss exceeds x, on a log x axis.
  function exceedance(series, demand) {
    const W = 440, H = 170, L = 38, B = 30, T = 8;
    const xmax = Math.max(...series.flatMap((s) => s.values));
    const lx = (v) => L + (Math.log10(Math.max(v, 1)) / Math.log10(xmax)) * (W - L - 8);
    const ymax = Math.max(...series.map((s) => s.values.filter((v) => v > 0).length / s.values.length));
    const ly = (p) => T + (1 - p / ymax) * (H - T - B);
    let out = `<svg class="chart" viewBox="0 0 ${W} ${H}" role="img" aria-label="Loss exceedance curve">`;
    out += `<line class="axis" x1="${L}" x2="${W - 8}" y1="${H - B}" y2="${H - B}"/><line class="axis" x1="${L}" x2="${L}" y1="${T}" y2="${H - B}"/>`;
    for (let e = 0; 10 ** e <= xmax; e++) {
      out += `<text x="${lx(10 ** e)}" y="${H - B + 13}" text-anchor="middle">${fmt(10 ** e)}</text>`;
    }
    for (const p of [0, ymax / 2, ymax]) out += `<text x="${L - 4}" y="${ly(p) + 3}" text-anchor="end">${pct(p, 0)}</text>`;
    out += `<text x="${(L + W) / 2}" y="${H - 2}" text-anchor="middle">unserved pallets/day (log scale) — share of ${fmt(demand)} total</text>`;
    for (const s of series) {
      const v = s.values.filter((x) => x > 0).sort((a, b) => a - b);
      const N = s.values.length;
      let d = `M${lx(1)},${ly(v.length / N)}`;
      v.forEach((x, i) => (d += ` H${lx(x)} V${ly((v.length - i - 1) / N)}`));
      out += `<path class="line ${s.cls || ""}" d="${d}"><title>${esc(s.name)}</title></path>`;
    }
    out += `</svg>`;
    return out;
  }

  function laneLinks(keys) {
    return keys
      .map(([u, v]) => {
        const l = laneIndex.get(laneKey(u, v));
        return l ? `<a href="#" class="lane-link" data-lane="${l.i}">${esc(laneName(u, v))}</a>` : esc(laneName(u, v));
      })
      .join(", ");
  }

  function wireLaneLinks(root) {
    for (const a of root.querySelectorAll("[data-lane]")) {
      a.addEventListener("click", (e) => {
        e.preventDefault();
        selectLane(Number(a.dataset.lane));
      });
    }
  }

  // ------------------------------------------------------------------ playback on the map

  // Lanes as wide as their goods; the others step back.
  function paintGoods(goods) {
    map.root.classList.add("live");
    if (!goods) return;
    for (const l of lanes) {
      const n = Math.abs(goods[l.i]);
      map.laneStyle(l, n ? { strokeWidth: `${(1 + 3.4 * Math.sqrt(n / 9000)).toFixed(2)}px`, opacity: "" } : { strokeWidth: "", opacity: 0.35 });
    }
  }

  // One moment of a replay: the damage present, what was just repaired, and who goes short.
  function paintReplay(scene) {
    const { state, today, network, broken, back, events: active } = scene;
    map.reset();
    paintGoods(state.goods);
    if (network === "plan") for (const l of planLanes) map.lane(l, "built");
    for (const e of active) map.footprint(e.fp, e.kind, esc(e.label));
    for (const i of state.degraded) map.lane(lanes[i], "degraded");
    for (const i of state.failed) map.lane(lanes[i], "failed");
    for (const i of back) map.lane(lanes[i], "repaired");
    for (const i of state.isolated) map.site(sites[i], "isolated");
    for (const i of state.outages) map.cross(sites[i], `<b>${esc(siteName(sites[i].id))}</b><br>out of service`);
    for (const h of broken) {
      if (h.type === "outages") map.cross(sites[h.index], `<b>${esc(siteName(sites[h.index].id))}</b><br>out of service`);
      else map.lane(lanes[h.index], h.type);
    }
    const det = S.tab === "events" && network === "now" && state.day === 0 && !broken.length && active.length ? D.events.details[String(S.event)] : null;
    if (det) for (const i of det.bottlenecks) map.lane(lanes[i], "bottleneck");
    // The demand each prefecture misses; without goods only the points no plant reaches are known.
    const missing = (s) => {
      const out = new Map();
      if (s?.short) for (const [i, n] of s.short) out.set(D.geo.prefectures[i].name, n);
      else for (const i of s?.isolated ?? []) out.set(sites[i].pref, (out.get(sites[i].pref) || 0) + sites[i].demand);
      return out;
    };
    const total = new Map(D.geo.prefectures.map((x) => [x.name, x.demand]));
    const short = missing(state), saved = new Map([...missing(today)].filter(([pref]) => !short.has(pref)));
    const top = (m, sign, cls) => [...m].sort((a, b) => b[1] - a[1]).slice(0, 6).map(([pref, n]) => [siteIndex.get(`hub:${pref}`), `${sign}${fmt(n)}`, cls]);
    for (const [pref, n] of short) map.tint(pref, n / total.get(pref));
    for (const [pref, n] of saved) map.tint(pref, n / total.get(pref), "var(--add)");
    map.tags([...top(short, "−"), ...top(saved, "+", "saved")]);
    map.legend([
      ...(state.goods ? [["var(--goods)", "goods on their way", "dot"]] : []),
      ["var(--fail)", "lane cut"],
      ["var(--warn)", "slowed", "dash"],
      ["var(--iso)", state.short ? "short of goods (pallets a day)" : "cut off (pallets a day)", "area"],
      ...(det ? [["var(--cut)", "in every minimum cut"]] : []),
      ...(network === "plan" ? [["var(--add)", "built by the plan"], ["var(--add)", state.short ? "would be short today" : "would be cut off today", "area"]] : []),
    ]);
  }

  // The figures that change while time passes, on both networks.
  function liveTable(rows) {
    return `<div class="wide"><table class="live"><thead><tr><th></th><th class="num" data-column="now">Today's network</th><th class="num" data-column="plan">With the plan</th></tr></thead><tbody>
      ${rows.map(([key, label, unit]) => `<tr><th scope="row">${label} <span class="muted">${unit}</span></th><td class="num" data-live="now.${key}"></td><td class="num" data-live="plan.${key}"></td></tr>`).join("")}</tbody></table></div>`;
  }

  function showLive(where) {
    const timeline = player.timeline;
    if (S.tab !== "replay") return;
    for (const network of T.NETWORKS) {
      const s = T.stateAt(timeline, network, where);
      const values = {
        unserved: fmt(s.unserved), cutOff: fmt(s.cutOff), lost: fmt(T.lostUntil(timeline, network, where)),
        damage: `${fmt(s.failed.size)} · ${fmt(s.degraded.size)} · ${fmt(s.outages.size)}`,
      };
      for (const [key, value] of Object.entries(values)) {
        const cell = panel.querySelector(`[data-live="${network}.${key}"]`);
        if (cell && cell.textContent !== value) {
          cell.textContent = value;
          cell.classList.toggle("hurt", key === "unserved" && s.unserved > 0);
        }
      }
    }
    for (const cell of panel.querySelectorAll("[data-column]")) cell.classList.toggle("shown", cell.dataset.column === player.network);
    const list = $("chapters");
    if (list.dataset.network !== player.network) fillChapters(list, timeline);
    let current = -1;
    if (where.day != null) chapters.forEach((c, i) => c.clock <= player.clock + 1e-6 && (current = i));
    if (list.dataset.current === String(current)) return;
    list.dataset.current = String(current);
    [...list.children].forEach((li, i) => {
      li.classList.toggle("current", i === current);
      li.classList.toggle("past", i < current);
      if (i === current && list.scrollHeight > list.clientHeight) list.scrollTop = li.offsetTop - list.clientHeight / 2 + li.offsetHeight / 2;
    });
  }

  // The events of a year or the days of an event, told for the network on the map; a click jumps there.
  function fillChapters(list, timeline) {
    chapters = T.chapters(D, timeline, player.network);
    const peak = Math.max(1, timeline.peak), months = D.replay.month_days, year = timeline.kind === "year";
    const bar = (n, cls) => `<i class="${cls}" style="width:${(n / peak) * 100}%"></i>`;
    list.innerHTML = chapters
      .map((c, i) => `<li class="${c.effect ?? "loss"}"><button type="button" data-chapter="${i}">
        <b>${year ? T.dateOf(c.day, months) : c.title}</b>
        <span>${year ? `<em>${esc(c.title)}</em>. ` : ""}${esc(c.text)}</span>
        <span class="pair" title="undelivered: ${fmt(c.unserved[0])} a day, with the plan ${fmt(c.unserved[1])}">${bar(c.unserved[0], "")}${bar(c.unserved[1], "after")}</span></button></li>`)
      .join("");
    for (const b of list.querySelectorAll("[data-chapter]")) b.addEventListener("click", () => player.seek(chapters[Number(b.dataset.chapter)].clock));
    list.dataset.network = player.network;
    delete list.dataset.current;
  }

  const timelines = new Map();
  const timelineOf = (key, make) => timelines.get(key) || timelines.set(key, make()).get(key);
  const eventTimeline = (id) => timelineOf(`event ${id}`, () => T.eventTimeline(D, events.findIndex((e) => e.id === id)));

  // The part of the map an event concerns: its footprint where it meets the network, and every
  // lane and site it hits.
  function sceneOf(e) {
    const touched = [...e.failed, ...e.degraded].flatMap((i) => [siteIndex.get(lanes[i].u), siteIndex.get(lanes[i].v)]);
    const affected = [...touched, ...e.outages.map((i) => sites[i]), ...e.isoPoints.map((i) => sites[i])].map((s) => [s.x, s.y]);
    const near = map.footprintXY(e.fp).filter(([x, y]) => sites.some((s) => Math.abs(s.x - x) < 60 && Math.abs(s.y - y) < 60));
    return affected.length ? [...affected, ...near] : map.footprintXY(e.fp);
  }

  // ------------------------------------------------------------------ Replay

  function renderReplay() {
    const chosen = scenarios.find((s) => s.id === S.scenario);
    if (!chosen) {
      panel.innerHTML = `<div class="box"><h2>Nothing to replay</h2><p class="muted small">No event of this report costs a delivery.</p></div>`;
      player.unload();
      map.reset();
      return;
    }
    const year = chosen.year, e = eventById.get(chosen.event);
    const timeline = year ? timelineOf(`year ${year.id}`, () => T.yearTimeline(D, year.id)) : eventTimeline(e.id);
    const chip = (s) => `<button type="button" data-scenario="${s.id}" aria-pressed="${s === chosen}">${esc(s.name)}</button>`;
    const [lost, lostAfter] = year ? year.lost : [e.lost, e.lostAfter];
    const rare = year ? 1 / (1 - year.percentile) : 0;
    const costly = timeline.strikes.flatMap((s) => s.events).filter((x) => x.lost > 0).length;
    const intro = year
      ? `${fmt(year.events.length)} events on the days they strike, ${fmt(costly)} of which cost deliveries. ${rare <= 2 ? "Half of the simulated years lose more, half less." : `One simulated year in ${fmt(rare)} loses more.`}`
      : `The worst ${KIND_LABEL[e.kind].toLowerCase()} of ${fmt(D.risk.kinds[e.kind])} simulated ones.`;
    panel.innerHTML = `
      <div class="box">
        <div class="scenarios" role="group" aria-label="What to replay">
          ${[["One disaster", scenarios.filter((s) => !s.year)], ["A whole year", scenarios.filter((s) => s.year)]].map(([label, list]) => (list.length ? `<div><span>${label}</span>${list.map(chip).join("")}</div>` : "")).join("")}
        </div>
        <h2>${esc(year ? chosen.name : e.label)}</h2>
        <p class="muted small">${intro} Until the last repair it costs <b>${fmt(lost)}</b> pallet-days on today's network and <b>${fmt(lostAfter)}</b> with the plan (¥${fmt(D.plan.spent)} billion).</p>
        ${liveTable([["unserved", "Not arriving", "pallets a day"], ["cutOff", "Reached by no plant", "pallets a day"], ["damage", "Lanes cut · slowed · sites down", ""], ["lost", "Lost so far", "pallet-days"]])}
        <ol class="chapters" id="chapters"></ol>
      </div>
      ${year ? yearsBox() : ""}
      <div class="box">
        <h3>Reading the map</h3>
        <ul class="small plain">
          <li><b>Dots are goods</b> on their way from the plants (blue) over trunk and depot lanes: the more and the bigger, the more pallets. They show direction and volume, not a time scale.</li>
          <li><b>Red regions</b> miss part of what they ordered, with the pallets a day that do not arrive. When goods run short the quickest deliveries go first.</li>
          <li><b>With the plan</b> shows the same ${year ? "year" : "disaster"} on the network after the investments (<a href="#plan">how they were chosen</a>); green regions get what they would miss today.</li>
          ${year ? `<li><b>Seasons</b> only decide when an event comes (typhoons in late summer, snow in winter); how often it comes are the rates of the <a href="#annual">Annual</a> view.</li>` : `<li>Any of the ${fmt(events.length)} simulated events can be replayed in the <a href="#events/${e.id}">Events</a> view.</li>`}
        </ul>
        <h3>What is computed</h3>
        <p class="small muted">Every day on which something breaks or is repaired is a commit of the network with the day as its timestamp, so moving along the time axis is <code>as_of(day)</code>.
          The flow and path indexes followed ${fmt(D.replay.work.states)} such states with <code>at()</code>. The goods are a second computation, from scratch: the quickest way to deliver as much as possible (<code>min_cost_flow</code>).
          On every state both leave exactly the same demand undelivered. The page only plays the result back; within a strike it draws the order in which lanes break from the event's path, while the model applies the event at once.</p>
      </div>`;
    for (const b of panel.querySelectorAll("[data-scenario]")) b.addEventListener("click", () => go("replay", b.dataset.scenario));
    player.load(timeline, { play: true });
    map.fly(year ? null : sceneOf(e));
  }
  painters.replay = paintReplay;

  // How the losses of the simulated years are spread, with the years that can be replayed.
  function yearsBox() {
    const Y = D.replay.simulated, W = 440, H = 112, B = 30, n = Y.edges.length, bw = (W - 8) / n;
    const max = Math.max(...Y.histogram.flat());
    const short = (x) => (x >= 1000 ? `${x / 1000}k` : String(x));
    let out = `<svg class="chart" viewBox="0 0 ${W} ${H + B}" role="img" aria-label="Simulated years by the pallet-days they lose, on today's network and with the plan">`;
    out += `<line class="axis" x1="4" x2="${W - 4}" y1="${H}" y2="${H}"/>`;
    Y.histogram.forEach((counts, j) => counts.forEach((c, i) => {
      const h = (c / max) * (H - 26), x = 6 + i * bw + j * (bw / 2 - 2);
      out += `<rect class="bar${j ? " after" : ""}" x="${x}" y="${H - h}" width="${bw / 2 - 4}" height="${h}"><title>${fmt(c)} years lose ${fmt(Y.edges[i])}${i + 1 < n ? `–${fmt(Y.edges[i + 1])}` : " or more"}${j ? " with the plan" : ""}</title></rect>`;
    }));
    Y.edges.forEach((e, i) => (out += `<text x="${6 + i * bw}" y="${H + 13}" text-anchor="${i ? "middle" : "start"}">${short(e)}</text>`));
    for (const y of D.replay.years) {
      const i = Y.edges.findLastIndex((e) => e <= y.lost[0]);
      out += `<text class="val" x="${6 + i * bw + bw / 4}" y="${H - (Y.histogram[0][i] / max) * (H - 26) - 5}" text-anchor="middle">${esc((YEAR_NAME[y.id] ?? y.id).split(" ")[0])}</text>`;
    }
    out += `<text x="${W / 2}" y="${H + B - 2}" text-anchor="middle">pallet-days lost in a year (bin edges) — number of simulated years</text></svg>`;
    return `<div class="box"><h3>How bad is a year?</h3>
      <p class="muted small">${fmt(Y.years)} simulated years: events arrive at the annual rates (${fmt(Y.events_per_year, 1)} a year). The average year loses ${fmt(Y.mean[0])} pallet-days, ${fmt(Y.mean[1])} with the plan, close to the expected annual loss (${fmt(D.annual.before.eal)} and ${fmt(D.annual.after.eal)}); most years lose far less, because a few catastrophes make up most of the average.</p>
      ${out}<p class="legend-inline small"><span style="color:var(--accent)">■</span> today's network · <span style="color:var(--add)">■</span> with the plan</p></div>`;
  }

  // ------------------------------------------------------------------ Risk

  function renderRisk() {
    const R = D.risk, demand = D.network.demand, st = R.structure, cutInfo = R.criticality;
    const crit = lanes.filter((l) => l.critical[1] > 0).sort((a, b) => b.critical[1] - a.critical[1]);
    const top = crit.slice(0, 12);
    const maxC = top.length ? top[0].critical[1] : 1;
    const iso = Object.entries(R.isolation_by_pref).sort((a, b) => b[1] - a[1]).slice(0, 10);
    const maxIso = iso.length ? iso[0][1] : 1;
    const depots = st.articulation_points.filter((s) => s.startsWith("depot:"));
    const cores = Object.entries(st.hub_cores).filter(([, k]) => k === st.degeneracy).map(([h]) => siteName(h));
    panel.innerHTML = `
      <div class="box">
        <h2>How much demand does a disaster cut off?</h2>
        <p class="muted small">${fmt(R.events)} equally likely events applied to the current network (${esc(D.quarters.at(-1).label)}).
          Unserved demand is the shortfall of the maximum flow from the plants to the delivery points, in pallets per day, on the day of the event;
          lost pallet-days add it up over the event's recovery (see the Annual tab for frequencies).</p>
        <div class="stats">
          ${stat(fmt(R.expected_unserved, 1), "expected unserved", pct(R.expected_unserved / demand, 2))}
          ${stat(fmt(R.p95_unserved), "95th percentile")}
          ${stat(fmt(R.p99_unserved), "99th percentile")}
          ${stat(fmt(R.max_unserved), "worst event", pct(R.max_unserved / demand, 1))}
          ${stat(pct(R.share_with_loss, 1), "events with any loss")}
          ${stat(fmt(R.expected_isolated, 1), "expected cut off", "no route at all")}
          ${stat(fmt(R.expected_lost), "expected lost pallet-days", "per event, until repaired")}
        </div>
        ${histogram([{ name: "events", values: R.histogram }], BUCKETS)}
      </div>
      <div class="box">
        <h3>Critical lanes</h3>
        <p class="muted small">Lanes in <em>every</em> minimum cut when an event leaves capacity short (cut-off demand excluded): the minimal cut (closest to the plants) and the maximal one (closest to the customers, found on a reversed copy of the capacity layer) both contain them, so more capacity on any of them delivers more.
          The shortfall is split evenly over them. ${cutInfo.shortfall_events === cutInfo.unique ? `The minimum cut was unique in all ${fmt(cutInfo.shortfall_events)} events with a shortfall.` : `The minimum cut was unique in ${fmt(cutInfo.unique)} of ${fmt(cutInfo.shortfall_events)} events with a shortfall.`}
          ${cutInfo.unattributed ? `${fmt(cutInfo.unattributed, 2)} pallets/day per event stay unattributed: no lane lies in every minimum cut of those events (production rather than lane capacity was short, or bottlenecks lay in series).` : ""} Click a lane for its history.</p>
        <div class="wide"><table><thead><tr><th>Lane</th><th class="num">Capacity</th><th class="num">Events</th><th>Expected shortfall</th></tr></thead><tbody>
        ${top.map((l) => `<tr class="clickable" data-lane="${l.i}"><td>${laneLinks([[l.u, l.v]])} <span class="muted small">${esc(kindLabel(l.kind))}</span></td>
          <td class="num">${fmt(l.capacity)}</td><td class="num">${fmt(l.critical[0])}</td>
          <td class="bar-cell"><i style="width:${(l.critical[1] / maxC) * 100}%"></i><span>${fmt(l.critical[1], 2)}</span></td></tr>`).join("")}
        </tbody></table></div>
      </div>
      <div class="box">
        <h3>Where customers get cut off</h3>
        <p class="muted small">Expected demand per event with no route from any plant, by prefecture (the map's bubbles).</p>
        <div class="wide"><table><tbody>${iso.map(([p, v]) => `<tr><td>${esc(p)}</td><td class="bar-cell"><i style="width:${(v / maxIso) * 100}%"></i><span>${fmt(v, 1)}</span></td></tr>`).join("")}</tbody></table></div>
      </div>
      <div class="box">
        <h3>Single points of failure</h3>
        <p class="small"><b>Trunk bridges</b> (removing one disconnects the network, <code>bridges</code>): ${laneLinks(st.bridges) || "none"}
          <span class="muted">— ${fmt(st.bridges_total)} bridges in total.</span></p>
        <p class="small"><b>Supply dominators</b> (every path from any plant crosses them, <code>dominator_tree</code>):
          ${Object.entries(st.dominated).map(([n, d]) => `${esc(siteName(n))} via ${esc(siteName(d))}`).join("; ") || "none"}.</p>
        <p class="small"><b>Articulation points</b> (<code>articulation_points</code>): ${fmt(st.articulation_points_total)} sites, including
          ${fmt(st.articulation_points.length - depots.length)} regional hubs${depots.length ? ` and the ${depots.length === 1 ? "depot" : "depots"} ${depots.map((d) => esc(siteName(d))).join(", ")}` : ""}.</p>
        <p class="small"><b>Densest core</b> (<code>core_numbers</code>): degeneracy ${fmt(st.degeneracy)}; hubs in the ${st.degeneracy}-core: ${esc(cores.join(", ") || "none")}.</p>
      </div>`;
    wireLaneLinks(panel);

    map.reset();
    for (const l of crit) {
      const p = Math.sqrt(l.critical[1] / maxC);
      map.laneStyle(l, { stroke: `color-mix(in srgb, var(--fail) ${Math.round(25 + 75 * p)}%, var(--edge))`, strokeWidth: `${1.6 + 5 * p}px`, opacity: 1 });
    }
    for (const [pref, v] of Object.entries(R.isolation_by_pref)) {
      const hub = siteIndex.get(`hub:${pref}`);
      if (hub && v > 0) map.bubble(hub, 6 + 40 * Math.sqrt(v / maxIso), `<b>${esc(pref)}</b><br>${fmt(v, 1)} pallets/day cut off per event (expected)`);
    }
    map.legend([
      ["var(--fail)", "lane colour and width: expected shortfall"],
      ["var(--iso)", "bubble: expected cut-off demand", "dot"],
      ["var(--typhoon)", "sea route", "dash"],
      ["var(--proposed)", "tunnel/bridge"],
    ]);
  }

  // ------------------------------------------------------------------ Annual

  // Lost pallet-days against the return period (years between events that lose at least as much),
  // both on log scales, as steps from each sampled event's annual exceedance rate.
  function returnChart(series) {
    const W = 440, H = 190, L = 50, B = 34, T = 8, R = 10;
    const pts = series.map((s) => s.curve.map(([x, rate]) => [1 / rate, x]).reverse());
    const all = pts.flat();
    const tmin = Math.min(...all.map((p) => p[0])), tmax = Math.max(...all.map((p) => p[0]));
    const ymax = Math.max(...all.map((p) => p[1])), ymin = Math.max(1, Math.min(...all.map((p) => p[1])));
    const lt0 = Math.floor(Math.log10(tmin)), lt1 = Math.ceil(Math.log10(tmax));
    const ly0 = Math.floor(Math.log10(ymin)), ly1 = Math.ceil(Math.log10(ymax));
    const sx = (t) => L + ((Math.log10(t) - lt0) / Math.max(1e-9, lt1 - lt0)) * (W - L - R);
    const sy = (y) => T + (1 - (Math.log10(Math.max(y, 1)) - ly0) / Math.max(1e-9, ly1 - ly0)) * (H - T - B);
    let out = `<svg class="chart" viewBox="0 0 ${W} ${H}" role="img" aria-label="Lost pallet-days against the return period, before and after the plan">`;
    out += `<line class="axis" x1="${L}" x2="${W - R}" y1="${H - B}" y2="${H - B}"/><line class="axis" x1="${L}" x2="${L}" y1="${T}" y2="${H - B}"/>`;
    for (let e = lt0; e <= lt1; e++) out += `<text x="${sx(10 ** e)}" y="${H - B + 13}" text-anchor="middle">${fmt(10 ** e, e < 0 ? -e : 0)}</text>`;
    for (let e = ly0; e <= ly1; e++) out += `<text x="${L - 4}" y="${sy(10 ** e) + 3}" text-anchor="end">${fmt(10 ** e)}</text>`;
    out += `<text x="${(L + W) / 2}" y="${H - 2}" text-anchor="middle">return period in years (log scale) — lost pallet-days of one event (log scale)</text>`;
    pts.forEach((p, j) => {
      let d = `M${sx(p[0][0])},${sy(p[0][1])}`;
      for (let i = 1; i < p.length; i++) d += ` H${sx(p[i][0])} V${sy(p[i][1])}`;
      out += `<path class="line ${series[j].cls || ""}" d="${d}"><title>${esc(series[j].name)}</title></path>`;
    });
    return out + `</svg>`;
  }

  // Rows of two bars (before and after) with a label; values share one scale.
  function pairBars(rows, unit) {
    const max = Math.max(1e-9, ...rows.flatMap((r) => [r.before, r.after]));
    return `<div class="wide"><table><thead><tr><th>${esc(unit)}</th><th class="num">now</th><th class="num">with the plan</th><th class="bars"><span class="sr">bars</span></th></tr></thead><tbody>
      ${rows.map((r) => `<tr><td>${r.label}</td><td class="num">${fmt(r.before)}</td><td class="num">${fmt(r.after)}</td>
        <td class="pair" aria-hidden="true"><i style="width:${(r.before / max) * 100}%"></i><i class="after" style="width:${(r.after / max) * 100}%"></i></td></tr>`).join("")}
    </tbody></table></div>`;
  }

  function renderAnnual() {
    const A = D.annual, B = A.before, F = A.after, smp = A.sample, days = A.days;
    const regionOf = (by) => {
      const out = {};
      for (const [k, v] of Object.entries(by)) {
        const region = k.split("/")[1];
        out[region] = (out[region] || 0) + v;
      }
      return out;
    };
    const rb = regionOf(B.by_area), ra = regionOf(F.by_area);
    const areas = Object.keys(B.by_area).filter((k) => B.by_area[k] > 0 || F.by_area[k] > 0).sort((a, b) => B.by_area[b] - B.by_area[a]);
    const areaRows = areas.slice(0, 12).map((k) => {
      const [kind, region] = k.split("/");
      return { label: `<span class="chip ${kind}">${KIND_LABEL[kind]}</span> ${esc(region === "Japan" ? "all regions" : region)}`, before: B.by_area[k], after: F.by_area[k] || 0 };
    });
    const spanRows = B.by_step.map((v, k) => ({ label: `days ${days[k]}–${days[k + 1]}`, before: v, after: F.by_step[k] })).filter((r) => r.before > 0 || r.after > 0);
    const periods = Object.keys(B.return_levels).map(Number);
    const maxSampled = Math.max(...B.curve.map((p) => p[0]));
    const rateRows = [...A.rates].sort((a, b) => KINDS.indexOf(a.kind) - KINDS.indexOf(b.kind) || REGIONS.indexOf(a.region) - REGIONS.indexOf(b.region) || a.area.localeCompare(b.area));
    const reduction = (F.eal - B.eal) / B.eal;
    panel.innerHTML = `
      <div class="box">
        <h2>What does a year of hazards cost?</h2>
        <p class="muted small">Expected annual loss (EAL): the demand left unserved while an event's damage is repaired, in pallet-days, times how often such events happen.
          The frequencies are <b>illustrative</b> annual rates per hazard and region (below), not a hazard assessment. Estimated on a stratified sample of ${fmt(smp.events)} events
          (all ${fmt(smp.strata)} strata of the event generator, at least ${fmt(smp.floor)} events each), independent of the sample the planner used.</p>
        <div class="stats">
          ${stat(`${fmt(B.eal)} ± ${fmt(B.eal_se)}`, "EAL now", "pallet-days per year ± standard error")}
          ${stat(`${fmt(F.eal)} ± ${fmt(F.eal_se)}`, "EAL with the plan", `${signed(reduction * 100, 0)}%`)}
          ${stat(fmt(B.loss_events_per_year, 1), "events per year with a loss", `of ${fmt(smp.events_per_year, 1)} modelled`)}
          ${stat(`${fmt(B.return_levels["100"])} → ${fmt(F.return_levels["100"])}`, "100-year loss", "pallet-days, one event")}
        </div>
        ${returnChart([{ name: "current network", curve: B.curve, cls: "" }, { name: "with the portfolio", curve: F.curve, cls: "after" }])}
        <p class="legend-inline small"><span style="color:var(--accent)">━</span> current network · <span style="color:var(--add)">━</span> with the portfolio — an event losing at least this much happens once in so many years on average</p>
      </div>
      <div class="box">
        <h3>Return levels</h3>
        <p class="muted small">Lost pallet-days of one event exceeded on average once in the given number of years. Beyond the rarest sampled events the levels stop growing (the largest sampled loss is ${fmt(maxSampled)}): the sample cannot show rarer losses.</p>
        <div class="wide"><table><thead><tr><th>Return period</th><th class="num">now</th><th class="num">with the plan</th></tr></thead><tbody>
          ${periods.map((t) => `<tr><td>${fmt(t)} years</td><td class="num">${fmt(B.return_levels[t])}</td><td class="num">${fmt(F.return_levels[t])}</td></tr>`).join("")}
        </tbody></table></div>
      </div>
      <div class="box">
        <h3>Where the annual loss comes from</h3>
        <p class="muted small">EAL by hazard and region of the event (the source zone's region for earthquakes; typhoon tracks cross several regions). The map's bubbles show the total by region.</p>
        ${pairBars(areaRows, "Hazard and region")}
      </div>
      <div class="box">
        <h3>How the loss spreads over the recovery</h3>
        <p class="muted small">Every damaged lane and site comes back on a repair day drawn for the event (synthetic durations by hazard and damage). Each checkpoint after the event is a branch of the one before with the repairs since, and the flow index follows the chain with <code>at()</code>; the loss of a span is its unserved demand times its days.</p>
        ${pairBars(spanRows, "Span after the event")}
      </div>
      <div class="box">
        <h3>Illustrative annual rates</h3>
        <p class="muted small">Events per year of each kind and area. The sampler draws magnitudes with a flat Gutenberg–Richter slope (b ≈ ${fmt(A.b_value.sampler, 2)}) to see strong earthquakes often; the annual model weights each earthquake back to b = ${fmt(A.b_value.annual, 1)}.
          “Share” is the area's probability among the sampler's events.</p>
        <div class="wide"><table><thead><tr><th>Hazard</th><th>Area</th><th class="num">per year</th><th class="num">share</th></tr></thead><tbody>
          ${rateRows.map((r) => `<tr><td>${KIND_LABEL[r.kind]}</td><td>${esc(r.area === "Japan" ? "all of Japan (sampled tracks)" : r.area)}</td><td class="num">${fmt(r.rate, 2)}</td><td class="num">${pct(r.generator_share, 2)}</td></tr>`).join("")}
        </tbody></table></div>
      </div>`;

    map.reset();
    map.dim(true);
    const maxRegion = Math.max(1, ...Object.values(rb));
    for (const [region, hubName] of Object.entries(REGION_HUB)) {
      const hub = siteIndex.get(`hub:${hubName}`);
      const v = rb[region] || 0;
      if (hub && v > 0) {
        map.bubble(hub, 8 + 46 * Math.sqrt(v / maxRegion), `<b>${esc(region)}</b><br>EAL ${fmt(v)} → ${fmt(ra[region] || 0)} pallet-days/year with the plan`);
      }
    }
    map.legend([["var(--iso)", "bubble: EAL by region (typhoons not included)", "dot"]]);
  }

  // ------------------------------------------------------------------ Events

  // Unserved and cut-off demand of one event from the day of the event until it is repaired:
  // steps over the checkpoint days (square-root day scale, so the first days stay readable).
  function recoveryChart(rows) {
    const W = 440, H = 150, L = 46, B = 30, T = 10, R = 12;
    const end = Math.max(rows.at(-1)[0], 1);
    const ymax = Math.max(1, ...rows.map((r) => r[1]));
    const sx = (d) => L + (Math.sqrt(d) / Math.sqrt(end)) * (W - L - R);
    const sy = (y) => T + (1 - y / ymax) * (H - T - B);
    let out = `<svg class="chart" viewBox="0 0 ${W} ${H}" role="img" aria-label="Unserved and cut-off demand during the recovery">`;
    out += `<line class="axis" x1="${L}" x2="${W - R}" y1="${H - B}" y2="${H - B}"/><line class="axis" x1="${L}" x2="${L}" y1="${T}" y2="${H - B}"/>`;
    for (const [d] of rows) out += `<text x="${sx(d)}" y="${H - B + 13}" text-anchor="middle">${fmt(d)}</text>`;
    for (const y of [0, ymax / 2, ymax]) out += `<text x="${L - 4}" y="${sy(y) + 3}" text-anchor="end">${fmt(y)}</text>`;
    out += `<text x="${(L + W) / 2}" y="${H - 2}" text-anchor="middle">days after the event (square-root scale) — pallets/day</text>`;
    for (const [col, cls, name] of [[1, "", "unserved"], [2, "cutoff", "cut off from every plant"]]) {
      let d = `M${sx(rows[0][0])},${sy(rows[0][col])}`;
      for (let i = 1; i < rows.length; i++) d += ` H${sx(rows[i][0])} V${sy(rows[i][col])}`;
      out += `<path class="line ${cls}" d="${d}"><title>${name}</title></path>`;
    }
    for (const [d, u, c] of rows) out += `<circle class="dot" cx="${sx(d)}" cy="${sy(u)}" r="2.5"><title>day ${fmt(d)}: ${fmt(u)} unserved, ${fmt(c)} cut off</title></circle>`;
    return out + `</svg><p class="legend-inline small"><span style="color:var(--accent)">━</span> unserved · <span style="color:var(--iso)">━</span> cut off from every plant</p>`;
  }


  const passesKind = (e) => S.kind === "all" || e.kind === S.kind;
  const passesLoss = (e) => !S.lossOnly || e.unserved > 0;

  function filteredEvents() {
    const list = events.filter((e) => passesKind(e) && passesLoss(e));
    const by = { loss: (a, b) => b.unserved - a.unserved || a.id - b.id, lost: (a, b) => b.lost - a.lost || a.id - b.id, severity: (a, b) => b.severity - a.severity || a.id - b.id, id: (a, b) => a.id - b.id, gain: (a, b) => b.lost - b.lostAfter - (a.lost - a.lostAfter) || a.id - b.id };
    return list.sort(by[S.sort]);
  }

  function renderEvents() {
    const kindButtons = ["all", ...KINDS]
      .map((k) => `<button type="button" data-kind="${k}">${k === "all" ? "All" : KIND_LABEL[k]}</button>`)
      .join("");
    panel.innerHTML = `
      <div class="box">
        <h2>Replay any of the ${fmt(events.length)} events</h2>
        <p class="muted small">Pick one: it strikes and the repairs follow. Each event was realised once against every element of the network and applied as its own branch of the current version.</p>
        <div class="filters">${kindButtons}
          <select id="sort" aria-label="Sort events">
            <option value="loss">largest loss on the day</option><option value="lost">most lost pallet-days</option>
            <option value="gain">largest gain from the plan</option>
            <option value="severity">severity</option><option value="id">event number</option></select>
          <button type="button" id="loss-only">with loss only</button></div>
        <div class="event-list" id="event-list" role="listbox" aria-label="Events"></div>
        <p class="muted small"><span id="event-count"></span> events · loss in unserved pallets/day · ↑/↓, Page Up/Down, Home and End to step through</p>
      </div>
      <div id="event-detail"></div>`;
    $("sort").value = S.sort;
    $("sort").addEventListener("change", (e) => ((S.sort = e.target.value), listEvents()));
    $("loss-only").addEventListener("click", () => ((S.lossOnly = !S.lossOnly), listEvents()));
    for (const b of panel.querySelectorAll("[data-kind]")) b.addEventListener("click", () => ((S.kind = b.dataset.kind), listEvents()));
    const box = $("event-list");
    box.addEventListener("click", (e) => {
      const row = e.target.closest("[data-event]");
      if (row) selectEvent(Number(row.dataset.event));
    });
    box.addEventListener("keydown", (e) => {
      const rows = [...box.children], i = rows.indexOf(e.target.closest("[data-event]"));
      const next = { ArrowDown: i + 1, ArrowUp: i - 1, PageDown: i + 10, PageUp: i - 10, Home: 0, End: rows.length - 1 }[e.key];
      if (next === undefined || i < 0) return;
      e.preventDefault();
      const row = rows[Math.min(rows.length - 1, Math.max(0, next))];
      selectEvent(Number(row.dataset.event));
      row.focus();
    });
    listEvents();
  }

  // Fills the list with the events that pass the filters; the controls around it stay as they are.
  function listEvents() {
    const list = filteredEvents();
    // The details, the map and the URL show a listed event: keep the selection while the filters
    // keep it, otherwise select the first listed event, or none when no event passes the filters.
    const kept = list.some((e) => e.id === S.event);
    if (!kept) S.event = list.length ? list[0].id : null;
    for (const b of panel.querySelectorAll("[data-kind]")) b.setAttribute("aria-pressed", String(b.dataset.kind === S.kind));
    $("loss-only").setAttribute("aria-pressed", String(S.lossOnly));
    const maxLoss = Math.max(1, ...list.map((e) => e.unserved));
    $("event-list").innerHTML = list
      .map(
        (e) => `<button type="button" class="event-row ${e.kind}" data-event="${e.id}" role="option" tabindex="-1" title="${esc(e.label)}">
          <span class="muted">#${e.id}</span>
          <span class="label">${esc(e.label)}</span><span class="loss bar-cell"><i style="width:${(e.unserved / maxLoss) * 100}%"></i><span>${fmt(e.unserved)}</span></span></button>`,
      )
      .join("");
    $("event-count").textContent = fmt(list.length);
    if (S.event == null) return showNoEvent();
    // An event that stays goes on with its replay.
    if (kept && $("event-detail").firstChild) markEvent(S.event);
    else selectEvent(S.event);
    $("event-list").querySelector(".active").scrollIntoView({ block: "nearest" });
  }

  // Marks the selected event. It is the one stop of the list on the way through the page with Tab.
  function markEvent(id) {
    for (const r of $("event-list").children) {
      const on = Number(r.dataset.event) === id;
      r.classList.toggle("active", on);
      r.setAttribute("aria-selected", String(on));
      r.tabIndex = on ? 0 : -1;
    }
  }

  // No event passes the filters: nothing is selected, so no details or overlay are shown.
  function showNoEvent() {
    history.replaceState(null, "", "#events");
    $("event-detail").innerHTML = `<div class="box"><h2>No event passes these filters</h2>
      <p class="muted small">Choose another hazard${S.lossOnly ? " or turn off “with loss only”" : ""} to replay an event.</p></div>`;
    player.unload();
    map.home();
    map.reset();
    map.legend([]);
  }

  function selectEvent(id) {
    S.event = id;
    markEvent(id);
    history.replaceState(null, "", `#events/${id}`);
    const e = eventById.get(id);
    const det = D.events.details[String(id)];
    const N = D.network, base = N.kpi;
    const isoByPref = {};
    for (const i of e.isoPoints) isoByPref[sites[i].pref] = (isoByPref[sites[i].pref] || 0) + sites[i].demand;
    const failedTrunk = e.failed.filter((i) => TRUNK.has(lanes[i].kind));
    const failedLocal = e.failed.length - failedTrunk.length + e.localFailed;
    const degradedTrunk = e.degraded.filter((i) => TRUNK.has(lanes[i].kind));
    const degradedLocal = e.degraded.length - degradedTrunk.length + e.localDegraded;
    const names = (ids) => ids.map((i) => `<a href="#" data-lane="${i}">${esc(laneName(lanes[i].u, lanes[i].v))}</a>`).join(", ");
    const shortfall = e.unserved - e.isolated;
    let under = `<p class="muted small">Detailed index statistics are kept for the ${fmt(D.meta.params.top_events)} worst events and the worst of each kind.</p>`;
    if (det) {
      const rows = Object.entries(det.indexes)
        .map(([name, s]) => {
          const extra = Object.entries(s).filter(([k]) => k !== "mode" && k !== "reason").map(([k, v]) => `${k.replace(/_/g, " ")} ${typeof v === "boolean" ? (v ? "yes" : "no") : fmt(v)}`).join(" · ");
          return `<tr><td><code>${name}</code></td><td>${esc(s.mode)}</td><td class="small">${esc(extra)}${s.reason ? `<br><span class="muted">${esc(s.reason)}</span>` : ""}</td></tr>`;
        })
        .join("");
      under = `<h3>Under the hood</h3>
        <p class="small">Branch <code>${esc(det.version_id)}</code> of version <code>${esc(det.parent_version_id)}</code>
          (time layer <code>${esc(det.time_version_id)}</code>), content digest <code>${esc(det.content_digest)}…</code>.
          <code>Paths.diff</code> reported ${T.plural(det.changed_distances, "changed distance")}, ${fmt(det.slower_points)} of them delivery points
          that became slower; the time layer split into ${fmt(det.fragments)} fragment${det.fragments === 1 ? "" : "s"}.</p>
        ${det.bottlenecks.length || det.bottleneck_local ? `<p class="small"><b>Lanes in every minimum cut</b> (trunk and depot lanes): ${names(det.bottlenecks) || "none"}${det.bottleneck_local ? ` and ${T.plural(det.bottleneck_local, "last-mile lane")}` : ""}.
          ${det.cut_unique ? "The minimum cut is unique." : `The minimum cut is not unique${det.other_cut_lanes.length ? `; these lanes lie in some minimum cut but not in all: ${names(det.other_cut_lanes)}` : ""}.`}</p>` : ""}
        <h3>Recovery</h3>
        <p class="muted small">Each checkpoint is a branch of the one before with the repairs completed since; the flow and path indexes follow the chain with <code>at()</code>. Fully repaired on day ${fmt(det.recovery.at(-1)[0])}.</p>
        ${recoveryChart(det.recovery)}
        <div class="wide"><table><thead><tr><th>Index</th><th>Update</th><th>Work</th></tr></thead><tbody>${rows}</tbody></table></div>`;
    }
    $("event-detail").innerHTML = `<div class="box">
      <h2><span class="chip ${e.kind}">${KIND_LABEL[e.kind]}</span> ${esc(e.label)}</h2>
      <p class="muted small">Event #${e.id}${e.cached ? " · outcome reused from an identical branch (content-digest cache)" : ""}
        · <button class="mini" id="zoom-event">Zoom to the event</button>${eventTimeline(id).goods ? "" : `
        · its replay shows lanes, sites and cut-off customers; the goods were computed for the ${fmt(Object.keys(D.replay.events).length)} worst events`}</p>
      <div class="stats">
        ${stat(fmt(e.unserved), "unserved pallets/day", pct(e.unserved / N.demand, 2))}
        ${stat(fmt(e.isolated), "cut off from every plant")}
        ${stat(fmt(Math.max(0, shortfall)), "short of capacity")}
        ${stat(`${fmt(e.lead, 1)} min`, "mean lead time", `${signed(e.lead - base.lead_mean, 1)} min`)}
        ${stat(pct(e.within, 1), "served within a day", `${signed((e.within - base.within_day) * 100, 1)} pt`)}
        ${stat(fmt(e.after), "unserved after the plan", signed(e.after - e.unserved))}
        ${stat(fmt(e.lost), "lost pallet-days", e.shortDays ? `short for ${fmt(e.shortDays)} day${e.shortDays === 1 ? "" : "s"}` : "")}
        ${stat(fmt(e.lostAfter), "lost after the plan", signed(e.lostAfter - e.lost))}
      </div>
      <p class="small"><b>${T.plural(failedTrunk.length, "trunk lane")} failed</b>${failedTrunk.length ? `: ${names(failedTrunk)}` : ""}${degradedTrunk.length ? `; <b>${fmt(degradedTrunk.length)} degraded</b>: ${names(degradedTrunk)}` : ""}.
        Local network: ${T.plural(failedLocal, "lane")} failed, ${fmt(degradedLocal)} degraded${e.outages.length ? `; <b>${T.plural(e.outages.length, "site")} down</b>: ${e.outages.map((i) => esc(siteName(sites[i].id))).join(", ")}` : ""}.</p>
      ${e.isoPoints.length ? `<p class="small"><b>${T.plural(e.isoPoints.length, "delivery point")} cut off</b>: ${Object.entries(isoByPref).sort((a, b) => b[1] - a[1]).map(([p, d]) => `${esc(p)} ${fmt(d)}`).join(", ")} pallets/day.</p>` : ""}
      ${under}</div>`;
    wireLaneLinks($("event-detail"));
    watchFrames($("event-detail"));
    $("zoom-event").addEventListener("click", () => map.fly(sceneOf(e)));
    player.load(eventTimeline(id), { play: true });
    map.fly(sceneOf(e));
  }
  painters.events = paintReplay;

  // ------------------------------------------------------------------ History

  function renderHistory() {
    const timeline = timelineOf("quarters", () => T.quarterTimeline(D));
    player.load(timeline, { clock: timeline.segments[S.quarter].start });
  }
  painters.history = (scene) => {
    S.quarter = scene.index;
    history.replaceState(null, "", `#history/${S.quarter}`);
    renew(drawQuarter, { preventScroll: true });
    paintGoods(scene.goods);
  };

  function drawQuarter() {
    const Q = D.quarters;
    const q = Q[S.quarter];
    const prev = S.quarter ? Q[S.quarter - 1] : null;
    const metric = (name, a, b, d = 0, better = "lower", unit = "") => {
      const delta = a == null ? null : b - a;
      const good = delta == null || delta === 0 ? "" : (delta < 0) === (better === "lower") ? "delta-good" : "delta-bad";
      return `<tr><td>${name}</td><td class="num">${a == null ? "–" : fmt(a, d) + unit}</td><td class="num">${fmt(b, d)}${unit}</td>
        <td class="num ${good}">${delta == null ? "" : signed(delta, d)}</td></tr>`;
    };
    const r0 = prev?.risk, r1 = q.risk, k0 = prev?.kpi, k1 = q.kpi;
    let changes = "";
    if (q.changes) {
      const rows = [];
      const demandRows = q.changes.rows.filter((r) => r[0] === "demand");
      for (const [kind, u, v, a, b] of q.changes.rows) {
        if (kind === "demand") continue;
        const what = { add: `+ lane, capacity ${fmt(b)}`, remove: `− lane (capacity was ${fmt(a)})`, capacity: `capacity ${fmt(a)} → ${fmt(b)}`, minutes: `transit ${fmt(a)} → ${fmt(b)} min`, supply: `production ${a == null ? "new" : fmt(a)} → ${fmt(b)}` }[kind];
        const l = laneIndex.get(laneKey(u, v));
        const name = kind === "supply" ? `plant at ${esc(siteName(v))}` : l ? `<a href="#" data-lane="${l.i}">${esc(laneName(u, v))}</a>` : esc(laneName(u, v));
        rows.push(`<tr><td>${name}</td><td>${what}</td></tr>`);
      }
      if (demandRows.length) {
        const a = demandRows.reduce((s, r) => s + (r[3] || 0), 0), b = demandRows.reduce((s, r) => s + (r[4] || 0), 0);
        rows.push(`<tr><td>demand of ${T.plural(demandRows.length, "delivery point")}</td><td>${fmt(a)} → ${fmt(b)} pallets/day</td></tr>`);
      }
      const sitesChanged = [
        ...q.changes.added_sites.map((s) => `<tr><td>${esc(siteName(s))}</td><td>+ site</td></tr>`),
        ...q.changes.removed_sites.map((s) => `<tr><td>${esc(siteName(s))}</td><td>− site</td></tr>`),
      ];
      const shown = [...sitesChanged, ...rows];
      changes = `<h3>Change set <span class="muted small">(<code>diff</code> of both layers, ${fmt(q.changes.rows.length)} ${q.changes.rows.length === 1 ? "row" : "rows"})</span></h3>
        <div class="wide"><table><tbody>${shown.slice(0, 14).join("")}${shown.length > 14 ? `<tr><td colspan="2" class="muted">… and ${fmt(shown.length - 14)} more</td></tr>` : ""}</tbody></table></div>`;
    }
    panel.innerHTML = `
      <div class="box">
        <h2>Two years of network changes</h2>
        <p class="muted small">Each quarter is a commit on the main line of both layers. The indexes were moved forward with <code>at()</code>, and each version was assessed against the same events (common random numbers), so the differences come from the network, not from sampling noise. Press play to watch the network change, or pick a quarter on the time axis. The dots are the goods of the intact network by the quickest routes.</p>
      </div>
      <div class="box">
        <h2>${esc(q.label)} — ${esc(q.note)}</h2>
        <p class="muted small">Version <code>${esc(q.version_id)}</code> (capacity) · <code>${esc(q.time_version_id)}</code> (time)</p>
        <div class="wide"><table><thead><tr><th>Measure</th><th class="num">${prev ? esc(prev.label) : ""}</th><th class="num">${esc(q.label)}</th><th class="num">Δ</th></tr></thead><tbody>
          ${metric("Expected unserved", r0?.expected_unserved, r1.expected_unserved, 1)}
          ${metric("95th percentile", r0?.p95_unserved, r1.p95_unserved)}
          ${metric("Worst event", r0?.max_unserved, r1.max_unserved)}
          ${metric("Events with loss", r0 ? r0.share_with_loss * 100 : null, r1.share_with_loss * 100, 1, "lower", "%")}
          ${metric("Expected cut off", r0?.expected_isolated, r1.expected_isolated, 1)}
          ${metric("Mean lead time, intact (min)", k0?.lead_mean, k1.lead_mean, 1)}
          ${metric("Served within a day, intact", k0 ? k0.within_day * 100 : null, k1.within_day * 100, 2, "higher", "%")}
          ${metric("Demand (pallets/day)", k0?.demand, k1.demand, 0, "none")}
        </tbody></table></div>
        ${changes || `<p class="small">The generated network: ${fmt(D.network.sites)} sites in the current version.</p>`}
      </div>`;
    wireLaneLinks(panel);

    map.reset();
    map.dim(true);
    map.showAbsent(false);
    if (q.changes) {
      const cls = { add: "added", remove: "removed", capacity: "changed", minutes: "changed" };
      for (const [kind, u, v] of q.changes.rows) {
        if (kind === "supply") map.ring(siteIndex.get(v), `<b>${esc(siteName(v))}</b><br>production changed`);
        else if (kind === "demand") map.site(siteIndex.get(u), "marked");
        else {
          const l = laneIndex.get(laneKey(u, v));
          if (l) map.lane(l, cls[kind]);
          else {
            const p = [siteIndex.get(u), siteIndex.get(v)].find((s) => s && s.kind === "point");
            if (p) map.site(p, "marked");
          }
        }
      }
      for (const s of q.changes.added_sites) map.ring(siteIndex.get(s), `<b>${esc(siteName(s))}</b><br>new site`);
      for (const s of q.changes.removed_sites) map.cross(siteIndex.get(s), `<b>${esc(siteName(s))}</b><br>closed`);
    }
    map.legend([
      ["var(--add)", "added"],
      ["var(--fail)", "removed", "dash"],
      ["var(--change)", "capacity or time changed"],
      ["var(--change)", "points re-homed or demand changed", "dot"],
      ["var(--iso)", "new site or plant", "◯"],
      ["var(--fail)", "closed site", "✕"],
    ]);
  }

  // ------------------------------------------------------------------ Plan

  function renderPlan() {
    const P = D.plan, demand = D.network.demand;
    const byId = new Map(P.projects.map((p) => [p.id, p]));
    const status = new Map();
    for (const s of P.steps) status.set(s.project, s.result);
    const chosen = new Set(P.portfolio);
    const colors = ["var(--add)", "color-mix(in srgb, var(--add) 70%, var(--accent))", "color-mix(in srgb, var(--add) 45%, var(--accent))", "color-mix(in srgb, var(--add) 25%, var(--accent))", "var(--accent)", "var(--proposed)"];
    const budget = P.portfolio
      .map((id, i) => `<i style="width:${(byId.get(id).cost / P.budget) * 100}%;background:${colors[i % colors.length]}" title="${esc(byId.get(id).name)}: ¥${byId.get(id).cost}B"></i>`)
      .join("");
    const before = P.risk_before, after = P.risk_after;
    const steps = P.steps
      .map((s) => {
        const p = byId.get(s.project);
        if (s.result === "merged") {
          const top = s.candidates.slice(0, 6);
          const max = Math.max(...top.map((c) => c[2]), 0.001);
          return `<li class="merged" data-built="${s.round}"><span class="chip merged">round ${s.round} · merged</span> <b>${esc(p.name)}</b> (¥${p.cost}B)<br>
            <span class="small">EAL ${fmt(s.eal_before)} → ${fmt(s.eal_after)} pallet-days/year, ${fmt(s.gain_per_billion_yen, 1)} per ¥B · version <code>${esc(s.version_id)}</code></span>
            <div class="small muted">${fmt(s.candidates.length)} candidates merged and evaluated this round (event states moved: ${fmt(s.candidates.reduce((n, c) => n + c[3], 0))}):</div>
            ${top.map((c) => `<div class="cand"><span>${esc(byId.get(c[0]).name)}</span><i class="${c[0] === s.project ? "win" : ""}" style="width:${Math.max(0, c[2] / max) * 100}%"></i><span class="num">${fmt(c[2], 1)}</span></div>`).join("")}</li>`;
        }
        if (s.result === "conflict") {
          const rows = s.conflicts
            .map((c) => `<tr><td>${c.lane[0] === "SRC" ? `production at ${esc(siteName(c.lane[1]))}` : esc(laneName(c.lane[0], c.lane[1]))}</td><td class="num">${c.base == null ? "none" : fmt(c.base)}</td><td class="num">${fmt(c.ours)}</td><td class="num">${fmt(c.theirs)}</td></tr>`)
            .join("");
          return `<li class="conflict"><span class="chip conflict">round ${s.round} · conflict</span> <b>${esc(p.name)}</b> cannot be merged: the plan already changed the same ${s.conflicts.length === 1 ? "value" : "values"} differently.
            <div class="wide"><table><thead><tr><th>Lane</th><th class="num">base</th><th class="num">plan</th><th class="num">project</th></tr></thead><tbody>${rows}</tbody></table></div></li>`;
        }
        return `<li class="over"><span class="chip over">round ${s.round} · over budget</span> <b>${esc(p.name)}</b> needs ¥${p.cost}B, ¥${s.budget_left}B left</li>`;
      })
      .join("");
    const projects = [...P.projects].sort((a, b) => b.gain_per_billion_yen - a.gain_per_billion_yen);
    const label = (id) => (chosen.has(id) ? '<span class="chip merged">chosen</span>' : status.get(id) === "conflict" ? '<span class="chip conflict">conflict</span>' : status.get(id) === "over budget" ? '<span class="chip over">budget</span>' : byId.get(id).gain > 0 ? '<span class="chip">not picked</span>' : '<span class="chip">no gain</span>');
    const A = D.annual, smp = P.sample, X = P.exact, full = X.at(-1);
    const names = (ids) => ids.map((id) => esc(byId.get(id) ? byId.get(id).name : id)).join(" · ");
    const sameSet = (a, b) => a.length === b.length && a.every((x) => b.includes(x));
    const exactRows = X.map((r) => `<tr><td class="num">¥${fmt(r.budget)}B</td><td class="num">${fmt(r.greedy.eal)}</td><td class="num">${fmt(r.best.eal)}</td>
        <td class="num">${r.proved ? pct(r.gap, 1) : `≤ ${pct(r.gap, 1)}`}</td><td class="num">${fmt(r.nodes)}</td><td>${r.proved ? "optimal" : "search stopped: bound"}</td></tr>`).join("");
    const screen = P.screening;
    panel.innerHTML = `
      <div class="box">
        <h2>Where should ¥${fmt(P.budget)} billion go?</h2>
        <p class="muted small">Each project is a branch of the current network. The planner minimises the expected annual loss (EAL, lost pallet-days per year with the
          illustrative rates of the Annual tab) on a stratified sample of ${fmt(smp.events)} events: ${fmt(smp.size)} in proportion to the ${fmt(smp.strata)} strata of the event generator,
          plus enough for at least ${fmt(smp.floor)} in every stratum, so rare places and strong earthquakes are always represented and weighted by how often they happen.
          Every round three-way merges each remaining project into the plan (<code>merge</code>), evaluates the merged version and keeps the best EAL reduction per billion yen.
          Mutually exclusive alternatives change the same lanes, so their merge conflicts. Press play to watch the plan grow round by round.</p>
        <div class="budget" role="img" aria-label="Budget spent">${budget}</div>
        <p class="small">¥${fmt(P.spent)}B of ¥${fmt(P.budget)}B: ${names(P.portfolio)}</p>
        <div class="stats">
          ${stat(`${fmt(P.baseline.eal)} → ${fmt(P.eal_after)}`, "EAL, planning sample", "pallet-days/year")}
          ${stat(`${fmt(A.before.eal)} → ${fmt(A.after.eal)}`, "EAL, independent sample", signed(((A.after.eal - A.before.eal) / A.before.eal) * 100, 0) + "%")}
          ${stat(`${fmt(before.expected_unserved)} → ${fmt(after.expected_unserved)}`, "expected unserved", "per event, on the day")}
          ${stat(`${fmt(P.lost_before)} → ${fmt(P.lost_after)}`, "lost pallet-days", "per event, until repaired")}
          ${stat(`${fmt(before.p99_unserved)} → ${fmt(after.p99_unserved)}`, "99th percentile")}
          ${stat(`${pct(before.share_with_loss, 0)} → ${pct(after.share_with_loss, 0)}`, "events with loss")}
        </div>
        <p class="muted small">Per-event figures over the ${fmt(before.events)} events of the main sample, none of which the planner used; the annual ones on a second stratified sample of ${fmt(A.sample.events)} events.</p>
        ${exceedance([{ name: "current network", values: events.map((e) => e.unserved), cls: "" }, { name: "with the portfolio", values: events.map((e) => e.after), cls: "after" }], demand)}
        <p class="legend-inline small"><span style="color:var(--accent)">━</span> current network · <span style="color:var(--add)">━</span> with the portfolio — share of events whose loss exceeds a value</p>
      </div>
      <div class="box">
        <h3>How good is the greedy portfolio?</h3>
        <p class="muted small">A branch-and-bound search over every portfolio within the budget (conflicting pairs excluded by their merges) finds the lowest EAL on the planning sample.
          Its bound adds the capacity each project brings across the plan's minimum cuts, capped by what all projects together save: a cut's capacity bounds the flow, whatever else is built.</p>
        <div class="wide"><table><thead><tr><th class="num">Budget</th><th class="num">Greedy EAL</th><th class="num">Best EAL</th><th class="num">Greedy gap</th><th class="num">Plans evaluated</th><th></th></tr></thead><tbody>${exactRows}</tbody></table></div>
        ${sameSet(full.best.portfolio, full.greedy.portfolio) ? `<p class="small">At ¥${fmt(full.budget)}B the greedy portfolio is the best one.</p>` : `<p class="small">At ¥${fmt(full.budget)}B the best portfolio (¥${fmt(full.best.spent)}B) is <b>${names(full.best.portfolio)}</b>, against the greedy <b>${names(full.greedy.portfolio)}</b> (¥${fmt(full.greedy.spent)}B).</p>`}
        <p class="small">The lazy greedy (CELF), which re-evaluates a project only when its gain from an earlier round could still lead, evaluated ${fmt(P.lazy.trials)} merged plans after the standalone ones instead of ${fmt(P.greedy_trials)}, and ${P.lazy.same ? "chose the same portfolio" : `chose ${names(P.lazy.portfolio)} (EAL ${fmt(P.lazy.eal)})`}.
          Its shortcut is exact only if a project never gains more once others are built, which projects that complement each other violate.</p>
        <p class="muted small">Screening: a project can only help at a checkpoint where one of its lanes crosses the plan's minimum cut, so ${fmt(screen.screened)} event checkpoints were skipped and ${fmt(screen.evaluated)} evaluated,
          each as a branch of the plan's own state there; ${fmt(screen.checked)} of them were rebuilt from scratch and compared.</p>
      </div>
      <div class="box"><h3>Greedy rounds</h3><ol class="steps">${steps}</ol></div>
      <div class="box">
        <h3>Candidate projects on their own</h3>
        <p class="muted small">Gain = EAL reduction in pallet-days per year ± its standard error, from the events of the planning sample in which the project helps (rare ones included);
          states = event checkpoints at which the project crossed the cut and was evaluated. Hover a row to see the project on the map, or click it to keep it there.</p>
        <div class="wide"><table><thead><tr><th>Project</th><th class="num">¥B</th><th class="num">Gain</th><th class="num">per ¥B</th><th class="num">Events</th><th class="num">States</th><th></th></tr></thead><tbody>
          ${projects.map((p) => `<tr class="clickable${S.project === p.id ? " active" : ""}" data-project="${p.id}" title="${esc(p.note)}"><td><button type="button" class="link" aria-pressed="${S.project === p.id}">${esc(p.name)}</button></td><td class="num">${fmt(p.cost)}</td><td class="num">${fmt(p.gain)} <span class="muted">± ${fmt(p.gain_se)}</span></td><td class="num">${fmt(p.gain_per_billion_yen, 1)}</td><td class="num">${fmt(p.events_with_gain)}</td><td class="num">${fmt(p.evaluated)}</td><td>${label(p.id)}</td></tr>`).join("")}
        </tbody></table></div>
      </div>`;
    for (const tr of panel.querySelectorAll("tr[data-project]")) {
      for (const type of ["mouseenter", "focusin"]) tr.addEventListener(type, () => highlightProject(tr.dataset.project));
      for (const type of ["mouseleave", "focusout"]) tr.addEventListener(type, () => highlightProject(S.project));
      tr.addEventListener("click", () => {
        S.project = S.project === tr.dataset.project ? null : tr.dataset.project;
        history.replaceState(null, "", S.project ? `#plan/${S.project}` : "#plan");
        for (const r of panel.querySelectorAll("tr[data-project]")) {
          r.classList.toggle("active", r.dataset.project === S.project);
          r.querySelector("button").setAttribute("aria-pressed", String(r.dataset.project === S.project));
        }
        highlightProject(S.project);
      });
    }

    // The network after some rounds: the projects built so far, the newest one marked.
    function paintRound(built) {
      map.reset();
      const mark = (id, cls) => {
        for (const [u, v] of byId.get(id).lanes) {
          const l = u === "SRC" ? null : laneIndex.get(laneKey(u, v));
          if (l) map.lane(l, cls);
          else map.ring(siteIndex.get(v), `<b>${esc(byId.get(id).name)}</b><br>${esc(byId.get(id).note)}`);
        }
      };
      P.portfolio.slice(0, built).forEach((id, i) => {
        mark(id, "chosen");
        if (i === built - 1) mark(id, "selected");
      });
      map.legend([["var(--goods)", "goods on their way", "dot"], ["var(--add)", "built so far"], ["var(--iso)", "stock or plant project", "◯"]]);
    }
    painters.plan = (scene) => {
      const built = scene.index;
      for (const li of panel.querySelectorAll("li[data-built]")) li.classList.toggle("later", Number(li.dataset.built) > built);
      if (built < P.portfolio.length) paintRound(built);
      else highlightProject(S.project);
      paintGoods(scene.goods);
    };
    function paint() {
      map.reset();
      map.dim(true);
      map.showAbsent(true);
      const rank = { project: 0, conflicting: 1, chosen: 2 };
      const best = new Map();
      for (const p of P.projects) {
        const cls = chosen.has(p.id) ? "chosen" : status.get(p.id) === "conflict" ? "conflicting" : "project";
        for (const [u, v] of p.lanes) {
          if (u === "SRC") {
            map.ring(siteIndex.get(v), `<b>${esc(p.name)}</b><br>${esc(p.note)}`);
            continue;
          }
          const l = laneIndex.get(laneKey(u, v));
          if (l && rank[cls] > (best.has(l) ? rank[best.get(l)] : -1)) best.set(l, cls);
        }
      }
      for (const [l, cls] of best) map.lane(l, cls);
    }
    function highlightProject(id) {
      paint();
      map.legend([
        ["var(--add)", "in the portfolio"],
        ["var(--conflict)", "conflicts with it"],
        ["var(--proposed)", "other candidates"],
        ["var(--iso)", "stock or plant project", "◯"],
      ]);
      const p = byId.get(id);
      if (!p) return;
      for (const [u, v] of p.lanes) {
        const l = u === "SRC" ? null : laneIndex.get(laneKey(u, v));
        if (l) map.lane(l, "selected");
        else map.ring(siteIndex.get(v), esc(p.name));
      }
    }
    const timeline = timelineOf("rounds", () => T.roundTimeline(D));
    player.load(timeline, { clock: timeline.seconds });
  }

  // ------------------------------------------------------------------ Families

  // Rows of two bars (one commodity, product families) on one scale, with the gap.
  function familyBars(rows) {
    const max = Math.max(1e-9, ...rows.flatMap((r) => [r.single, r.multi]));
    return `<div class="wide"><table><thead><tr><th>Event</th><th class="num">one commodity</th><th class="num">families</th><th class="num">gap</th><th class="bars"><span class="sr">bars</span></th></tr></thead><tbody>
      ${rows.map((r) => `<tr class="clickable" data-event="${r.id}"><td><a href="#events/${r.id}">${r.label}</a></td><td class="num">${fmt(r.single)}</td><td class="num">${fmt(r.multi, r.multi % 1 ? 1 : 0)}</td>
        <td class="num">${r.multi > r.single ? signed(r.multi - r.single, (r.multi - r.single) % 1 ? 1 : 0) : "="}</td>
        <td class="pair" aria-hidden="true"><i style="width:${(r.single / max) * 100}%"></i><i class="multi" style="width:${(r.multi / max) * 100}%"></i></td></tr>`).join("")}
    </tbody></table></div>`;
  }

  function renderFamilies() {
    const F = D.families, s = F.summary, sol = F.solver, demand = F.total_demand;
    const label = (id) => {
      const e = eventById.get(id);
      return e ? `${esc(KIND_LABEL[e.kind])} · ${esc(e.label)}` : `event ${esc(id)}`;
    };
    const famName = Object.fromEntries(F.families.map((f) => [f.id, f.name]));
    const before = F.events.map((r) => ({ id: r.id, label: label(r.id), single: r.single, multi: r.multi }));
    const after = F.events.map((r) => ({ id: r.id, label: label(r.id), single: r.single_after, multi: r.multi_after }));
    const gapRows = F.events.filter((r) => r.multi > r.single).sort((a, b) => b.multi - b.single - (a.multi - a.single) || a.id - b.id).slice(0, 10);
    // Lanes priced by the families' certificates against the single-commodity bottlenecks of the same events.
    const binding = new Map();
    for (const r of F.events) for (const i of r.bottlenecks) binding.set(i, (binding.get(i) || 0) + 1);
    const priced = F.lanes.map(([i, n]) => ({ l: lanes[i], n, single: binding.get(i) || 0 }));
    const onlyFamilies = priced.filter((p) => p.n > p.single);
    const intact = F.intact.multi === 0 && F.intact.multi_after === 0
      ? "The intact network serves every family in full, now and with the plan, so every gap below comes from the events."
      : `The intact network already falls ${fmt(F.intact.multi, 1)} pallets/day short under families (${fmt(F.intact.multi_after, 1)} with the plan).`;
    panel.innerHTML = `
      <div class="box">
        <h2>What if plants make different products?</h2>
        <p class="muted small">The other tabs use one commodity: any plant can serve any customer. Here each plant makes one of three product families, every delivery point needs each family in proportion to its national share,
          and the families share the lanes' capacity. The largest deliverable demand is then a maximum multicommodity flow — a linear program, solved exactly (rational arithmetic) by
          <code>multicommodity_flow</code> with column generation and a certificate checked before it is returned. Merging the families gives exactly the single-commodity network, so they can never deliver more; the gap is what one commodity misses. ${intact}</p>
        <div class="wide"><table><thead><tr><th>Family</th><th>Plants</th><th class="num">Share</th><th class="num">Demand</th><th class="num">Production</th></tr></thead><tbody>
        ${F.families.map((f) => `<tr><td>${esc(f.name)}</td><td>${f.plants.map(esc).join(", ")}</td><td class="num">${pct(f.share, 0)}</td><td class="num">${fmt(f.demand)}</td><td class="num">${fmt(f.production)}</td></tr>`).join("")}
        </tbody></table></div>
        <p class="muted small">Shares are the plants' shares of production, so each family has about the network's production headroom. ${F.mixed_nodes.length ? `Production outside these plants (${F.mixed_nodes.map((n) => esc(siteName(n))).join(", ")}) holds every family in proportion to its share.` : ""}</p>
        <div class="stats">
          ${stat(fmt(s.events), "reference events", "the worst ones and the worst of each kind")}
          ${stat(`${fmt(s.mean_single, 1)} → ${fmt(s.mean_multi, 1)}`, "mean unserved", "one commodity → families, pallets/day")}
          ${stat(`${fmt(s.worse)} / ${fmt(s.events)}`, "events worse under families", `up to ${fmt(s.max_gap, s.max_gap % 1 ? 1 : 0)} pallets/day more (${pct(s.max_gap / demand, 1)} of demand)`)}
          ${stat(`${fmt(s.mean_single_after, 1)} → ${fmt(s.mean_multi_after, 1)}`, "with the plan", `${T.plural(s.worse_after, "event")} still worse`)}
        </div>
      </div>
      <div class="box">
        <h3>Unserved demand on the day of the event</h3>
        <p class="muted small">Pallets per day for the current network; click an event to replay it.</p>
        ${familyBars(before)}
      </div>
      <div class="box">
        <h3>Which family falls short</h3>
        <p class="muted small">The events with the largest gaps, by family (unserved pallets/day under families).</p>
        <div class="wide"><table><thead><tr><th>Event</th>${F.families.map((f) => `<th class="num">${esc(f.name)}</th>`).join("")}<th class="num">one commodity</th></tr></thead><tbody>
        ${gapRows.map((r) => `<tr class="clickable" data-event="${r.id}"><td><a href="#events/${r.id}">${label(r.id)}</a></td>${F.families.map((f) => `<td class="num">${fmt(r.families[f.id], r.families[f.id] % 1 ? 1 : 0)}</td>`).join("")}<td class="num">${fmt(r.single)}</td></tr>`).join("") || `<tr><td colspan="${F.families.length + 2}" class="muted">No event is worse under families.</td></tr>`}
        </tbody></table></div>
      </div>
      <div class="box">
        <h3>Lanes the families make critical</h3>
        <p class="muted small">Lanes with a positive price in a family flow's certificate are saturated in <em>every</em> maximum flow of the families, and one more pallet per day of capacity there can raise the total by at most its price.
          ${onlyFamilies.length ? `${fmt(onlyFamilies.length)} of them are priced in more reference events than the single-commodity model finds them in every minimum cut.` : ""}
          ${F.priced_local ? `${fmt(F.priced_local)} last-mile links were priced too (not listed).` : ""}</p>
        <div class="wide"><table><thead><tr><th>Lane</th><th class="num">Capacity</th><th class="num">Families: priced in</th><th class="num">One commodity: in every minimum cut</th></tr></thead><tbody>
        ${priced.slice(0, 14).map((p) => `<tr class="clickable" data-lane="${p.l.i}"><td>${laneLinks([[p.l.u, p.l.v]])} <span class="muted small">${esc(kindLabel(p.l.kind))}</span></td>
          <td class="num">${fmt(p.l.capacity)}</td><td class="num">${fmt(p.n)}</td><td class="num">${fmt(p.single)}</td></tr>`).join("")}
        </tbody></table></div>
      </div>
      <div class="box">
        <h3>With the investment plan</h3>
        ${familyBars(after)}
      </div>
      <div class="box">
        <h3>Solver</h3>
        <p class="small muted">${fmt(sol.solves)} exact multicommodity flows of ${fmt(sol.commodities)} commodities (family × delivery point) each: median ${fmt(sol.seconds_median, 2)} s
          (${fmt(sol.seconds_total, 1)} s in all, at most ${fmt(sol.seconds_max, 2)} s), ${fmt(sol.rounds_median)} pricing rounds, ${fmt(sol.columns_median)} paths and ${fmt(sol.rows_median)} rows in the master problem (medians).
          The floating-point simplex found an exactly optimal basis in ${fmt(sol.float_basis_exact)} of ${fmt(sol.solves)} solves (${fmt(sol.exact_pivots)} exact pivots in all); every result's value equals the bound its certificate proves.</p>
      </div>`;
    for (const tr of panel.querySelectorAll("tr[data-event]")) tr.addEventListener("click", () => go("events", Number(tr.dataset.event)));
    wireLaneLinks(panel);

    map.reset();
    const maxN = Math.max(1, ...priced.map((p) => p.n));
    for (const i of binding.keys()) {
      if (!F.lanes.some(([j]) => j === i)) map.laneStyle(lanes[i], { stroke: "var(--fail)", strokeWidth: "2px", opacity: 1, strokeDasharray: "4 3" });
    }
    for (const p of priced) {
      const w = Math.sqrt(p.n / maxN);
      map.laneStyle(p.l, { stroke: `color-mix(in srgb, var(--proposed) ${Math.round(35 + 65 * w)}%, var(--edge))`, strokeWidth: `${1.8 + 5 * w}px`, opacity: 1 });
    }
    map.legend([
      ["var(--proposed)", "priced under families (width: events)"],
      ["var(--fail)", "in every minimum cut of one commodity only", "dash"],
      ["var(--typhoon)", "sea route", "dash"],
    ]);
  }

  // ------------------------------------------------------------------ Engine

  function renderEngine() {
    const E = D.engine, M = D.meta, P = D.plan;
    const parts = E.parts_us_median;
    const partName = { max_flow: "max flow (capacity layer)", sssp: "shortest paths (time layer)", connectivity: "fragments (derived; scratch: connectivity index)", kpi: "KPI update", total: "total per evaluation" };
    const rec = E.recovery, chainModes = rec.modes, frag = E.fragments, played = D.replay.work;
    const partRows = Object.entries(parts)
      .map(([k, v]) => `<tr${k === "total" ? ' style="font-weight:700"' : ""}><td>${partName[k]}</td><td class="num">${fmt(v.incremental, 1)}</td><td class="num">${fmt(v.paired, 1)}</td><td class="num">${fmt(v.fresh, 1)}</td><td class="num">${v.paired ? `${fmt(v.fresh / v.paired, 1)}×` : "–"}</td></tr>`)
      .join("");
    const modes = Object.entries(E.modes)
      .map(([name, m]) => {
        const inc = m.incremental || 0, reb = m.rebuild || 0, tot = inc + reb;
        const reasons = Object.entries(E.reasons[name] || {}).map(([r, n]) => `<li>${esc(r)} — ${fmt(n)}</li>`).join("");
        return `<p class="small"><code>${name}</code>: ${fmt(inc)} incremental, ${fmt(reb)} rebuilt (${pct(reb / tot, 1)})</p>
          <div class="meter"><i class="inc" style="width:${(inc / tot) * 100}%"></i><i class="reb" style="width:${(reb / tot) * 100}%"></i></div>
          ${reasons ? `<ul class="small muted">${reasons}</ul>` : ""}`;
      })
      .join("");
    const stages = Object.entries(M.stages);
    const smax = Math.max(...stages.map(([, s]) => s));
    panel.innerHTML = `
      <div class="box">
        <h2>What the engine did</h2>
        <p class="muted small">Every evaluation branches the network, applies the event, moves the flow and path indexes to the branch with <code>at()</code> and updates the KPIs from <code>Paths.diff</code>. Recovery adds a chain of branches per event, and the planner a branch per project and event state. Nothing is copied: versions share structure.</p>
        <div class="stats">
          ${stat(fmt(E.snapshots), "snapshots committed")}
          ${stat(fmt(E.evaluations), "event evaluations")}
          ${stat(fmt(E.merges), "three-way merges", `${fmt(E.conflicts)} conflicts`)}
          ${stat(fmt(E.cache_hits), "digest cache hits")}
          ${stat(`${fmt(E.checked)} / ${fmt(E.checked)}`, "recomputed and equal")}
          ${stat(`${fmt(M.seconds, 1)} s`, "whole pipeline")}
        </div>
        ${versionGraph()}
      </div>
      <div class="box">
        <h3>Incremental update vs recomputation</h3>
        <p class="muted small">Median microseconds. “All” covers every incremental evaluation; the paired columns are the ${fmt(E.checked)} evaluations that were also recomputed from scratch on the same snapshots — every recomputation matched (the run aborts otherwise).</p>
        <div class="wide"><table><thead><tr><th>Part</th><th class="num">All</th><th class="num">Paired</th><th class="num">Scratch</th><th class="num">Speed-up</th></tr></thead><tbody>${partRows}</tbody></table></div>
        <p class="small muted">Applying an event (branch, edits, commit of both layers): ${fmt(E.apply_us_median, 1)} µs median. 95th percentile of an incremental evaluation: ${fmt(E.incremental_us_p95, 1)} µs. Flow repairs reused the previous minimum cut ${fmt(E.reused_cut)} times; shortest paths relabelled ${fmt(E.changed_labels)} nodes in total.</p>
      </div>
      <div class="box"><h3>How the indexes updated</h3>${modes}
        <p class="muted small">A rebuild is the index's own decision when an incremental repair would cost more (or is unsupported); the reason is recorded in its statistics.
          The connectivity index no longer follows every event: a removal that disconnects a component rebuilds it by design, while the lab only needs the number of fragments,
          which it derives from the nodes <code>Paths.diff</code> reports as cut off (${fmt(frag.derived)} evaluations, ${fmt(frag.labelled)} cut-off nodes labelled in all). The index still follows the main line, the plans and the replayed events,
          and every recomputed evaluation compares the derived count with a fresh index.</p></div>
      <div class="box"><h3>Recovery chains and planning</h3>
        <div class="stats">
          ${stat(fmt(rec.chain_steps), "chain steps", "repairs, each a branch of the day before")}
          ${stat(fmt(rec.candidate_states), "project states", "branches of a plan's own event state")}
          ${stat(fmt(rec.screened), "states screened out", "no project lane across the cut")}
          ${stat(`${fmt(rec.checked)} / ${fmt(rec.checked)}`, "rebuilt from scratch and equal")}
        </div>
        <p class="small"><code>max_flow</code> along the chains and onto project states: ${fmt(chainModes.incremental || 0)} incremental, ${fmt(chainModes.rebuild || 0)} rebuilt (${pct((chainModes.rebuild || 0) / Math.max(1, (chainModes.incremental || 0) + (chainModes.rebuild || 0)), 1)}).
          Repairs and projects only add lanes and capacity, which the index handles incrementally under both policies.</p></div>
      <div class="box"><h3>Replays</h3>
        <div class="stats">
          ${stat(fmt(played.tracks), "timelines", "years and events, each on both networks")}
          ${stat(fmt(played.states), "states", "one commit per day on which something changes")}
          ${stat(`${fmt(played.fresh)} / ${fmt(played.fresh)}`, "recomputed and equal")}
          ${stat(`${fmt(played.seconds, 1)} s`, "with the goods")}
        </div>
        <p class="small">The network of every day is found again with <code>as_of(day)</code>, the next one is reached with <code>apply_diff</code>, and both indexes follow with <code>at()</code>: ${fmt(played.modes.incremental || 0)} incremental, ${fmt(played.modes.rebuild || 0)} rebuilt.
          The goods come from <code>min_cost_flow</code> on every state, which leaves exactly the demand undelivered that <code>max_flow</code> reports.</p></div>
      <div class="box"><h3>Where the time went</h3>
        <div class="wide"><table><tbody>${stages.map(([n, s]) => `<tr><td>${esc(n)}</td><td class="bar-cell" style="width:45%"><i style="width:${(s / smax) * 100}%;background:color-mix(in srgb, var(--accent) 45%, transparent)"></i><span>${fmt(s, 2)} s</span></td></tr>`).join("")}</tbody></table></div>
      </div>
      <div class="box"><h3>Run it yourself</h3>
        <pre><code>git clone https://github.com/yoichiozaki/chronograph &amp;&amp; cd chronograph
uv build --wheel --out-dir dist                  # builds the Rust extension
uv venv .venv &amp;&amp; uv pip install --python .venv dist/chronograph_vg-*.whl
PYTHONPATH=examples .venv/bin/python -m resilience_lab --out report.json
PYTHONPATH=examples .venv/bin/python -m resilience_lab --help   # seed, events, budget, …</code></pre>
        <p class="muted small">Parameters of this report: seed ${esc(M.params.seed)}, ${fmt(M.params.events)} events, ${fmt(M.params.quarter_events)} per quarter, stratified samples of ${fmt(M.params.plan_events)} events plus at least ${fmt(M.params.plan_floor)} per stratum (${fmt(P.sample.events)} events each), budget ¥${fmt(P.budget)}B, every ${fmt(M.params.check_every)}th evaluation recomputed.</p></div>`;
    map.reset();
    map.legend([
      ["var(--edge)", "expressway"],
      ["var(--proposed)", "tunnel/bridge"],
      ["var(--typhoon)", "sea route", "dash"],
      ["var(--accent)", "plant", "dot"],
    ]);
  }

  function versionGraph() {
    const Q = D.quarters, P = D.plan, M = D.meta.params;
    const W = 560, H = 262, y0 = 60, dx = 52;
    let s = `<svg class="vgraph" viewBox="0 0 ${W} ${H}" role="img" aria-label="Version graph">`;
    const xq = (i) => 26 + i * dx;
    for (let i = 0; i < Q.length; i++) {
      const x = xq(i);
      for (let k = -3; k <= 3; k++) s += `<line class="fan" x1="${x}" y1="${y0}" x2="${x + k * 5}" y2="${y0 - 26}"/>`;
      if (i) s += `<line class="edge" x1="${xq(i - 1) + 7}" y1="${y0}" x2="${x - 7}" y2="${y0}"/>`;
      s += `<circle class="node" cx="${x}" cy="${y0}" r="7"><title>${esc(Q[i].label)} · ${esc(Q[i].version_id)}</title></circle>`;
      s += `<text class="muted" x="${x}" y="${y0 + 22}" text-anchor="middle">${esc(Q[i].label.replace(/^20/, "’"))}</text>`;
    }
    s += `<text class="muted" x="${xq(0) - 8}" y="${y0 - 36}">${fmt(M.quarter_events)} event branches per quarter (${fmt(M.events)} on the latest)</text>`;
    const last = xq(Q.length - 1);
    const projects = P.projects.length;
    const py = 150, px0 = 40, pdx = (W - 80) / (projects - 1);
    for (let i = 0; i < projects; i++) {
      const x = px0 + i * pdx;
      s += `<line class="edge" x1="${last}" y1="${y0 + 7}" x2="${x}" y2="${py - 6}" opacity=".35"/>`;
      s += `<circle class="node proj" cx="${x}" cy="${py}" r="5"><title>${esc(P.projects[i].name)} · ${esc(P.projects[i].version_id)}</title></circle>`;
    }
    s += `<text class="muted" x="${px0 - 10}" y="${py + 22}">${fmt(projects)} project branches; their event states branch from the plan's own</text>`;
    const my = 215, merged = P.steps.filter((x) => x.result === "merged"), conflicts = P.steps.filter((x) => x.result === "conflict");
    const mx0 = 40, mdx = Math.min(80, (W - 140) / Math.max(1, merged.length));
    s += `<text class="muted" x="${mx0 - 10}" y="${my - 16}">portfolio: ${fmt(D.engine.merges)} three-way merges tried, ${fmt(merged.length)} kept, ${fmt(conflicts.length)} conflicts</text>`;
    merged.forEach((m, i) => {
      const x = mx0 + i * mdx;
      if (i) s += `<line class="edge" x1="${x - mdx + 7}" y1="${my}" x2="${x - 7}" y2="${my}"/>`;
      s += `<circle class="node merge" cx="${x}" cy="${my}" r="7"><title>+ ${esc(m.project)} · ${esc(m.version_id)}</title></circle>`;
      s += `<text x="${x}" y="${my + (i % 2 ? 34 : 21)}" text-anchor="middle" font-size="9">${esc(m.project)}</text>`;
    });
    s += `</svg>`;
    return s;
  }
})();
