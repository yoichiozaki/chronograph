"use strict";
// Resilience Lab viewer: renders data.json (written by examples/resilience_lab) as an interactive
// map and panels. No dependencies; every number shown comes from the report.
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

  const S = { tab: "risk", event: null, quarter: 0, lane: null, project: null, kind: "all", sort: "loss", lossOnly: false };
  let D, sites, siteIndex, lanes, laneIndex, events, eventById, quarterByVid, panel, map;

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
    }));
    eventById = new Map(events.map((e) => [e.id, e]));
    quarterByVid = new Map(D.quarters.map((q) => [q.version_id, q.label]));
    S.event = [...events].sort((a, b) => b.unserved - a.unserved || a.id - b.id)[0].id;
    S.quarter = D.quarters.length - 1;
    map = createMap();
    renderKpis();
    renderProvenance();
    for (const b of document.querySelectorAll("#tabs button")) b.addEventListener("click", () => go(b.dataset.tab));
    $("tabs").addEventListener("keydown", (e) => {
      if (e.key !== "ArrowRight" && e.key !== "ArrowLeft") return;
      const tabs = [...document.querySelectorAll("#tabs button")];
      const i = tabs.findIndex((b) => b.dataset.tab === S.tab);
      const next = tabs[(i + (e.key === "ArrowRight" ? 1 : tabs.length - 1)) % tabs.length];
      next.focus();
      go(next.dataset.tab);
    });
    window.addEventListener("hashchange", () => route(location.hash));
    route(location.hash);
  }

  // Hash routes: #risk, #events/<id>, #history/<quarter index>, #plan, #plan/<project>, #engine.
  function route(hash) {
    const [tab, arg] = hash.replace(/^#/, "").split("/");
    if (tab === "events" && arg != null && eventById.has(Number(arg))) {
      S.event = Number(arg);
      // A link to an event shows that event: drop the filters that would hide it.
      const e = eventById.get(S.event);
      if (!passesKind(e)) S.kind = "all";
      if (!passesLoss(e)) S.lossOnly = false;
    }
    if (tab === "history" && arg != null && D.quarters[Number(arg)]) S.quarter = Number(arg);
    if (tab === "plan") S.project = arg && D.plan.projects.some((p) => p.id === arg) ? arg : null;
    show(["risk", "events", "history", "plan", "engine"].includes(tab) ? tab : "risk");
  }

  function go(tab, arg) {
    const hash = `#${tab}${arg != null ? `/${arg}` : ""}`;
    if (location.hash !== hash) history.replaceState(null, "", hash);
    route(hash);
  }

  function show(tab) {
    S.tab = tab;
    for (const b of document.querySelectorAll("#tabs button")) b.setAttribute("aria-selected", String(b.dataset.tab === tab));
    ({ risk: renderRisk, events: renderEvents, history: renderHistory, plan: renderPlan, engine: renderEngine })[tab]();
    if (S.lane != null) map.inspect(lanes[S.lane]);
  }

  // ------------------------------------------------------------------ header and footer

  function renderKpis() {
    const n = D.network, r = D.risk, after = D.plan.risk_after, e = D.engine;
    const items = [
      ["Network", fmt(n.delivery_points), `delivery points · ${fmt(n.lanes)} lanes`],
      ["Demand", fmt(n.demand), "pallets per day"],
      ["Hazard events", fmt(r.events), Object.entries(r.kinds).map(([k, v]) => `${v} ${k}`).join(" · ")],
      ["Expected unserved", `${fmt(r.expected_unserved)} → ${fmt(after.expected_unserved)}`, "per event, before → after the plan"],
      ["Snapshots", fmt(e.snapshots), `${fmt(e.merges)} merges · ${fmt(e.conflicts)} conflicts`],
      ["Evaluations", fmt(e.evaluations), `${e.paired_speedup}× faster than recomputing (median)`],
    ];
    $("kpis").innerHTML = items.map(([t, v, s]) => `<div><dt>${esc(t)}</dt><dd>${esc(v)}<small>${esc(s)}</small></dd></div>`).join("");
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
    home.h = Math.max(...ys) + pad - home.y;
    let vb = { ...home };
    const setView = () => {
      root.setAttribute("viewBox", `${vb.x} ${vb.y} ${vb.w} ${vb.h}`);
      root.style.setProperty("--zs", (vb.w / home.w).toFixed(4));
    };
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
    for (const pts of byPref.values()) {
      const hull = convexHull(pts);
      if (hull.length >= 3) svg("polygon", { class: "hull", points: hull.map((p) => p.join(",")).join(" ") }, gHull);
    }
    svg("rect", { ...insetRect, class: "inset-frame", rx: 8 }, root);
    svg("text", { class: "inset-label", x: ib.x + 6, y: ib.y - 10, "font-size": 26 }, root).textContent = "Okinawa (inset)";
    const gFoot = svg("g", { mask: "url(#inset-mask)" }, root);
    const gFootInset = svg("g", { "clip-path": "url(#inset-clip)" }, root);
    const gBubble = svg("g", {}, root);
    const gLane = svg("g", {}, root);
    const gHit = svg("g", {}, root);
    const gSite = svg("g", {}, root);
    const gMark = svg("g", {}, root);
    const gLabel = svg("g", {}, root);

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
      const w = Math.min(home.w, Math.max(home.w / 16, vb.w * f));
      const k = w / vb.w;
      vb = { x: p.x - (p.x - vb.x) * k, y: p.y - (p.y - vb.y) * k, w, h: vb.h * k };
      setView();
    };
    const centre = () => ({ x: vb.x + vb.w / 2, y: vb.y + vb.h / 2 });
    $("zoom-in").addEventListener("click", () => zoomAt(centre(), 1 / 1.5));
    $("zoom-out").addEventListener("click", () => zoomAt(centre(), 1.5));
    $("zoom-reset").addEventListener("click", () => ((vb = { ...home }), setView()));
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
      if (!moved) root.setPointerCapture(drag.id), root.classList.add("dragging"), (tip.hidden = true);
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

    return {
      root,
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
        root.classList.remove("dim", "show-absent");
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
      // Fits the view to map points [x, y] (with a margin, at most 12× zoom, aspect kept).
      fit(xy) {
        if (!xy.length) return;
        const xs = xy.map((p) => p[0]), ys = xy.map((p) => p[1]), pad = 70;
        let w = Math.max(Math.max(...xs) - Math.min(...xs) + 2 * pad, home.w / 12);
        let h = Math.max(Math.max(...ys) - Math.min(...ys) + 2 * pad, home.h / 12);
        if (w / h > home.w / home.h) h = (w * home.h) / home.w;
        else w = (h * home.w) / home.h;
        w = Math.min(w, home.w);
        h = Math.min(h, home.h);
        const cx = (Math.min(...xs) + Math.max(...xs)) / 2, cy = (Math.min(...ys) + Math.max(...ys)) / 2;
        vb = { x: cx - w / 2, y: cy - h / 2, w, h };
        setView();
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
    };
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
    const crit = l.critical[0] ? `<br>in the minimum cut of ${fmt(l.critical[0])} events` : "";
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
        <div class="stat"><b>${fmt(l.critical[0])}</b><span>events where it is in the min cut</span></div>
        <div class="stat"><b>${fmt(l.critical[1], 2)}</b><span>expected shortfall attributed</span></div>
      </div>
      <p class="muted small">Capacity history from <code>Snapshot.edge_history</code> along the main line:</p>
      <table><thead><tr><th>Version</th><th>ID</th><th class="num">Capacity</th></tr></thead><tbody>${hist || '<tr><td colspan="3" class="muted">never changed</td></tr>'}</tbody></table></div>`;
    $("lane-close").addEventListener("click", () => {
      l.el.classList.remove("selected");
      S.lane = null;
      box.hidden = true;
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
        out += `<rect class="bar ${s.cls || ""}" x="${x}" y="${H + top - h}" width="${w - 1}" height="${h}"><title>${esc(s.name)}: ${fmt(v)} events (${labels[i]})</title></rect>`;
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

  // ------------------------------------------------------------------ Risk

  function renderRisk() {
    const R = D.risk, demand = D.network.demand, st = R.structure;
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
          Unserved demand is the shortfall of the maximum flow from the plants to the delivery points, in pallets per day.</p>
        <div class="stats">
          ${stat(fmt(R.expected_unserved, 1), "expected unserved", pct(R.expected_unserved / demand, 2))}
          ${stat(fmt(R.p95_unserved), "95th percentile")}
          ${stat(fmt(R.p99_unserved), "99th percentile")}
          ${stat(fmt(R.max_unserved), "worst event", pct(R.max_unserved / demand, 1))}
          ${stat(pct(R.share_with_loss, 1), "events with any loss")}
          ${stat(fmt(R.expected_isolated, 1), "expected cut off", "no route at all")}
        </div>
        ${histogram([{ name: "events", values: R.histogram }], BUCKETS)}
      </div>
      <div class="box">
        <h3>Critical lanes</h3>
        <p class="muted small">Lanes in the minimum cut when an event leaves capacity short (cut-off demand excluded); the shortfall is split evenly over the cut. Click a lane for its history.</p>
        <table><thead><tr><th>Lane</th><th class="num">Capacity</th><th class="num">Events</th><th>Expected shortfall</th></tr></thead><tbody>
        ${top.map((l) => `<tr class="clickable" data-lane="${l.i}"><td>${esc(laneName(l.u, l.v))} <span class="muted small">${esc(kindLabel(l.kind))}</span></td>
          <td class="num">${fmt(l.capacity)}</td><td class="num">${fmt(l.critical[0])}</td>
          <td class="bar-cell"><i style="width:${(l.critical[1] / maxC) * 100}%"></i><span>${fmt(l.critical[1], 2)}</span></td></tr>`).join("")}
        </tbody></table>
      </div>
      <div class="box">
        <h3>Where customers get cut off</h3>
        <p class="muted small">Expected demand per event with no route from any plant, by prefecture (the map's bubbles).</p>
        <table><tbody>${iso.map(([p, v]) => `<tr><td>${esc(p)}</td><td class="bar-cell"><i style="width:${(v / maxIso) * 100}%"></i><span>${fmt(v, 1)}</span></td></tr>`).join("")}</tbody></table>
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
    for (const tr of panel.querySelectorAll("tr[data-lane]")) tr.addEventListener("click", () => selectLane(Number(tr.dataset.lane)));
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

  // ------------------------------------------------------------------ Events

  const passesKind = (e) => S.kind === "all" || e.kind === S.kind;
  const passesLoss = (e) => !S.lossOnly || e.unserved > 0;

  function filteredEvents() {
    const list = events.filter((e) => passesKind(e) && passesLoss(e));
    const by = { loss: (a, b) => b.unserved - a.unserved || a.id - b.id, severity: (a, b) => b.severity - a.severity || a.id - b.id, id: (a, b) => a.id - b.id, gain: (a, b) => b.unserved - b.after - (a.unserved - a.after) || a.id - b.id };
    return list.sort(by[S.sort]);
  }

  function renderEvents() {
    const list = filteredEvents();
    // The details, the map and the URL show a listed event: keep the selection while the filters
    // keep it, otherwise select the first listed event, or none when no event passes the filters.
    if (!list.some((e) => e.id === S.event)) S.event = list.length ? list[0].id : null;
    const maxLoss = Math.max(1, ...list.map((e) => e.unserved));
    const kindButtons = ["all", ...KINDS]
      .map((k) => `<button data-kind="${k}" aria-pressed="${S.kind === k}">${k === "all" ? "All" : KIND_LABEL[k]}</button>`)
      .join("");
    panel.innerHTML = `
      <div class="box">
        <h2>Replay any of the ${fmt(events.length)} events</h2>
        <p class="muted small">Each event was realised once against every element of the network and applied as its own branch of the current version.</p>
        <div class="filters">${kindButtons}
          <select id="sort" aria-label="Sort events">
            <option value="loss">largest loss</option><option value="gain">largest gain from the plan</option>
            <option value="severity">severity</option><option value="id">event number</option></select>
          <button id="loss-only" aria-pressed="${S.lossOnly}">with loss only</button></div>
        <div class="event-list" id="event-list" role="listbox" aria-label="Events">
          ${list
            .map(
              (e) => `<button class="event-row ${e.kind}${e.id === S.event ? " active" : ""}" data-event="${e.id}" role="option" aria-selected="${e.id === S.event}" title="${esc(e.label)}">
              <span class="muted">#${e.id}</span>
              <span class="label">${esc(e.label)}</span><span class="loss bar-cell"><i style="width:${(e.unserved / maxLoss) * 100}%"></i><span>${fmt(e.unserved)}</span></span></button>`,
            )
            .join("")}
        </div>
        <p class="muted small">${fmt(list.length)} events · loss in unserved pallets/day · ↑/↓ to step through</p>
      </div>
      <div id="event-detail"></div>`;
    $("sort").value = S.sort;
    $("sort").addEventListener("change", (e) => ((S.sort = e.target.value), renderEvents()));
    $("loss-only").addEventListener("click", () => ((S.lossOnly = !S.lossOnly), renderEvents()));
    for (const b of panel.querySelectorAll("[data-kind]")) b.addEventListener("click", () => ((S.kind = b.dataset.kind), renderEvents()));
    const box = $("event-list");
    box.addEventListener("click", (e) => {
      const row = e.target.closest("[data-event]");
      if (row) selectEvent(Number(row.dataset.event));
    });
    box.addEventListener("keydown", (e) => {
      if (e.key !== "ArrowDown" && e.key !== "ArrowUp") return;
      e.preventDefault();
      const rows = [...box.querySelectorAll("[data-event]")];
      const i = rows.findIndex((r) => Number(r.dataset.event) === S.event);
      const next = rows[Math.min(rows.length - 1, Math.max(0, i + (e.key === "ArrowDown" ? 1 : -1)))];
      if (next) next.focus(), selectEvent(Number(next.dataset.event));
    });
    const active = box.querySelector(".active");
    if (active) active.scrollIntoView({ block: "nearest" });
    if (S.event == null) showNoEvent();
    else selectEvent(S.event);
  }

  // No event passes the filters: nothing is selected, so no details or overlay are shown.
  function showNoEvent() {
    history.replaceState(null, "", "#events");
    $("event-detail").innerHTML = `<div class="box"><h2>No event passes these filters</h2>
      <p class="muted small">Choose another hazard${S.lossOnly ? " or turn off “with loss only”" : ""} to replay an event.</p></div>`;
    map.reset();
    map.legend([]);
  }

  function selectEvent(id) {
    S.event = id;
    for (const r of document.querySelectorAll("#event-list [data-event]")) {
      const on = Number(r.dataset.event) === id;
      r.classList.toggle("active", on);
      r.setAttribute("aria-selected", String(on));
    }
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
          <code>Paths.diff</code> reported ${fmt(det.changed_distances)} changed distances, ${fmt(det.slower_points)} of them delivery points
          that became slower; the time layer split into ${fmt(det.fragments)} fragment${det.fragments === 1 ? "" : "s"}.</p>
        ${det.bottlenecks.length ? `<p class="small"><b>Minimum cut</b> (trunk and depot lanes): ${names(det.bottlenecks)}${det.bottleneck_local ? ` and ${fmt(det.bottleneck_local)} last-mile lanes` : ""}.</p>` : ""}
        <table><thead><tr><th>Index</th><th>Update</th><th>Work</th></tr></thead><tbody>${rows}</tbody></table>`;
    }
    $("event-detail").innerHTML = `<div class="box">
      <h2><span class="chip ${e.kind}">${KIND_LABEL[e.kind]}</span> ${esc(e.label)}</h2>
      <p class="muted small">Event #${e.id}${e.cached ? " · outcome reused from an identical branch (content-digest cache)" : ""}
        · <button class="mini" id="zoom-event">Zoom to the event</button></p>
      <div class="stats">
        ${stat(fmt(e.unserved), "unserved pallets/day", pct(e.unserved / N.demand, 2))}
        ${stat(fmt(e.isolated), "cut off from every plant")}
        ${stat(fmt(Math.max(0, shortfall)), "short of capacity")}
        ${stat(`${fmt(e.lead, 1)} min`, "mean lead time", `${signed(e.lead - base.lead_mean, 1)} min`)}
        ${stat(pct(e.within, 1), "served within a day", `${signed((e.within - base.within_day) * 100, 1)} pt`)}
        ${stat(fmt(e.after), "unserved after the plan", signed(e.after - e.unserved))}
      </div>
      <p class="small"><b>${fmt(failedTrunk.length)} trunk lanes failed</b>${failedTrunk.length ? `: ${names(failedTrunk)}` : ""}${degradedTrunk.length ? `; <b>${fmt(degradedTrunk.length)} degraded</b>: ${names(degradedTrunk)}` : ""}.
        Local network: ${fmt(failedLocal)} lanes failed, ${fmt(degradedLocal)} degraded${e.outages.length ? `; <b>${fmt(e.outages.length)} sites down</b>: ${e.outages.map((i) => esc(siteName(sites[i].id))).join(", ")}` : ""}.</p>
      ${e.isoPoints.length ? `<p class="small"><b>${fmt(e.isoPoints.length)} delivery points cut off</b>: ${Object.entries(isoByPref).sort((a, b) => b[1] - a[1]).map(([p, d]) => `${esc(p)} ${fmt(d)}`).join(", ")} pallets/day.</p>` : ""}
      ${under}</div>`;
    wireLaneLinks($("event-detail"));
    $("zoom-event").addEventListener("click", () => {
      // The footprint where it overlaps the network, and every element the event affected.
      const touched = [...e.failed, ...e.degraded].flatMap((i) => [siteIndex.get(lanes[i].u), siteIndex.get(lanes[i].v)]);
      const affected = [...touched, ...e.outages.map((i) => sites[i]), ...e.isoPoints.map((i) => sites[i])].map((s) => [s.x, s.y]);
      const near = map.footprintXY(e.fp).filter(([x, y]) => sites.some((s) => Math.abs(s.x - x) < 60 && Math.abs(s.y - y) < 60));
      map.fit(affected.length ? [...affected, ...near] : map.footprintXY(e.fp));
    });

    map.reset();
    map.dim(true);
    map.footprint(e.fp, e.kind, esc(e.label));
    for (const i of e.failed) map.lane(lanes[i], "failed");
    for (const i of e.degraded) map.lane(lanes[i], "degraded");
    if (det) for (const i of det.bottlenecks) map.lane(lanes[i], "bottleneck");
    for (const i of e.isoPoints) map.site(sites[i], "isolated");
    for (const i of e.outages) map.cross(sites[i], `<b>${esc(siteName(sites[i].id))}</b><br>out of service`);
    map.legend([
      [`var(--${e.kind === "earthquake" ? "quake" : e.kind})`, "footprint", "area"],
      ["var(--fail)", "failed"],
      ["var(--warn)", "degraded", "dash"],
      ...(det ? [["var(--cut)", "minimum cut"]] : []),
      ["var(--iso)", "cut off", "dot"],
      ["var(--fail)", "site down", "✕"],
    ]);
  }

  // ------------------------------------------------------------------ History

  function renderHistory() {
    const Q = D.quarters;
    const q = Q[S.quarter];
    const prev = S.quarter ? Q[S.quarter - 1] : null;
    const W = 440, H = 150, T = 18, B = 34, bw = (W - 10) / Q.length;
    const max = Math.max(...Q.map((x) => x.risk.expected_unserved));
    let chart = `<svg class="chart" viewBox="0 0 ${W} ${H}" role="img" aria-label="Expected unserved demand per quarter">`;
    chart += `<line class="axis" x1="4" x2="${W - 4}" y1="${H - B}" y2="${H - B}"/>`;
    Q.forEach((x, i) => {
      const h = (x.risk.expected_unserved / max) * (H - T - B);
      const X = 8 + i * bw;
      chart += `<rect class="bar hover${i === S.quarter ? " sel" : ""}" data-q="${i}" x="${X}" y="${H - B - h}" width="${bw - 10}" height="${h}" tabindex="0"><title>${esc(x.label)}: ${fmt(x.risk.expected_unserved, 1)}</title></rect>`;
      chart += `<text class="val" x="${X + (bw - 10) / 2}" y="${H - B - h - 4}" text-anchor="middle">${fmt(x.risk.expected_unserved)}</text>`;
      chart += `<text x="${X + (bw - 10) / 2}" y="${H - B + 13}" text-anchor="middle">${esc(x.label.replace(/^20/, "’"))}</text>`;
    });
    chart += `<text x="${W / 2}" y="${H - 4}" text-anchor="middle">expected unserved pallets/day over the first ${fmt(Q[0].risk.events)} events</text></svg>`;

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
        rows.push(`<tr><td>demand of ${fmt(demandRows.length)} delivery points</td><td>${fmt(a)} → ${fmt(b)} pallets/day</td></tr>`);
      }
      const sitesChanged = [
        ...q.changes.added_sites.map((s) => `<tr><td>${esc(siteName(s))}</td><td>+ site</td></tr>`),
        ...q.changes.removed_sites.map((s) => `<tr><td>${esc(siteName(s))}</td><td>− site</td></tr>`),
      ];
      const shown = [...sitesChanged, ...rows];
      changes = `<h3>Change set <span class="muted small">(<code>diff</code> of both layers, ${fmt(q.changes.rows.length)} ${q.changes.rows.length === 1 ? "row" : "rows"})</span></h3>
        <table><tbody>${shown.slice(0, 14).join("")}${shown.length > 14 ? `<tr><td colspan="2" class="muted">… and ${fmt(shown.length - 14)} more</td></tr>` : ""}</tbody></table>`;
    }
    panel.innerHTML = `
      <div class="box">
        <h2>Two years of network changes</h2>
        <p class="muted small">Each quarter is a commit on the main line of both layers. The indexes were moved forward with <code>at()</code>, and each version was assessed against the same events (common random numbers), so the differences come from the network, not from sampling noise. Click a bar.</p>
        ${chart}
      </div>
      <div class="box">
        <h2>${esc(q.label)} — ${esc(q.note)}</h2>
        <p class="muted small">Version <code>${esc(q.version_id)}</code> (capacity) · <code>${esc(q.time_version_id)}</code> (time)</p>
        <table><thead><tr><th>Measure</th><th class="num">${prev ? esc(prev.label) : ""}</th><th class="num">${esc(q.label)}</th><th class="num">Δ</th></tr></thead><tbody>
          ${metric("Expected unserved", r0?.expected_unserved, r1.expected_unserved, 1)}
          ${metric("95th percentile", r0?.p95_unserved, r1.p95_unserved)}
          ${metric("Worst event", r0?.max_unserved, r1.max_unserved)}
          ${metric("Events with loss", r0 ? r0.share_with_loss * 100 : null, r1.share_with_loss * 100, 1, "lower", "%")}
          ${metric("Expected cut off", r0?.expected_isolated, r1.expected_isolated, 1)}
          ${metric("Mean lead time, intact (min)", k0?.lead_mean, k1.lead_mean, 1)}
          ${metric("Served within a day, intact", k0 ? k0.within_day * 100 : null, k1.within_day * 100, 2, "higher", "%")}
          ${metric("Demand (pallets/day)", k0?.demand, k1.demand, 0, "none")}
        </tbody></table>
        ${changes || `<p class="small">The generated network: ${fmt(D.network.sites)} sites in the current version.</p>`}
      </div>`;
    for (const r of panel.querySelectorAll("rect[data-q]")) {
      const pick = () => go("history", Number(r.dataset.q));
      r.addEventListener("click", pick);
      r.addEventListener("keydown", (e) => (e.key === "Enter" || e.key === " ") && (e.preventDefault(), pick()));
    }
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
          return `<li class="merged"><span class="chip merged">round ${s.round} · merged</span> <b>${esc(p.name)}</b> (¥${p.cost}B)<br>
            <span class="small">expected unserved ${fmt(s.expected_unserved_before, 1)} → ${fmt(s.expected_unserved_after, 1)}, ${fmt(s.gain_per_billion_yen, 3)} per ¥B · version <code>${esc(s.version_id)}</code></span>
            <div class="small muted">${fmt(s.candidates.length)} candidates merged and evaluated this round:</div>
            ${top.map((c) => `<div class="cand"><span>${esc(byId.get(c[0]).name)}</span><i class="${c[0] === s.project ? "win" : ""}" style="width:${Math.max(0, c[2] / max) * 100}%"></i><span class="num">${fmt(c[2], 3)}</span></div>`).join("")}</li>`;
        }
        if (s.result === "conflict") {
          const rows = s.conflicts
            .map((c) => `<tr><td>${c.lane[0] === "SRC" ? `production at ${esc(siteName(c.lane[1]))}` : esc(laneName(c.lane[0], c.lane[1]))}</td><td class="num">${c.base == null ? "none" : fmt(c.base)}</td><td class="num">${fmt(c.ours)}</td><td class="num">${fmt(c.theirs)}</td></tr>`)
            .join("");
          return `<li class="conflict"><span class="chip conflict">round ${s.round} · conflict</span> <b>${esc(p.name)}</b> cannot be merged: the plan already changed the same ${s.conflicts.length === 1 ? "value" : "values"} differently.
            <table><thead><tr><th>Lane</th><th class="num">base</th><th class="num">plan</th><th class="num">project</th></tr></thead><tbody>${rows}</tbody></table></li>`;
        }
        return `<li class="over"><span class="chip over">round ${s.round} · over budget</span> <b>${esc(p.name)}</b> needs ¥${p.cost}B, ¥${s.budget_left}B left</li>`;
      })
      .join("");
    const projects = [...P.projects].sort((a, b) => b.gain_per_billion_yen - a.gain_per_billion_yen);
    const label = (id) => (chosen.has(id) ? '<span class="chip merged">chosen</span>' : status.get(id) === "conflict" ? '<span class="chip conflict">conflict</span>' : status.get(id) === "over budget" ? '<span class="chip over">budget</span>' : byId.get(id).gain > 0 ? '<span class="chip">not picked</span>' : '<span class="chip">no gain</span>');
    const baseLead = P.baseline.kpi.lead_mean;
    panel.innerHTML = `
      <div class="box">
        <h2>Where should ¥${fmt(P.budget)} billion go?</h2>
        <p class="muted small">Each project is a branch of the current network. The planner evaluates it on the first ${fmt(P.plan_events)} events, then builds a portfolio greedily:
          every round it three-way merges each remaining project into the plan (<code>merge</code>), evaluates the merged version and keeps the best reduction of expected unserved demand per billion yen.
          Mutually exclusive alternatives change the same lanes, so their merge conflicts.</p>
        <div class="budget" role="img" aria-label="Budget spent">${budget}</div>
        <p class="small">¥${fmt(P.spent)}B of ¥${fmt(P.budget)}B: ${P.portfolio.map((id) => esc(byId.get(id).name)).join(" · ")}</p>
        <div class="stats">
          ${stat(`${fmt(before.expected_unserved)} → ${fmt(after.expected_unserved)}`, "expected unserved", signed(((after.expected_unserved - before.expected_unserved) / before.expected_unserved) * 100, 0) + "%")}
          ${stat(`${fmt(before.p99_unserved)} → ${fmt(after.p99_unserved)}`, "99th percentile")}
          ${stat(`${pct(before.share_with_loss, 0)} → ${pct(after.share_with_loss, 0)}`, "events with loss")}
          ${stat(`${fmt(before.expected_isolated)} → ${fmt(after.expected_isolated)}`, "expected cut off")}
        </div>
        <p class="muted small">Before/after over all ${fmt(before.events)} events, including the ${fmt(before.events - P.plan_events)} the planner never saw.</p>
        ${exceedance([{ name: "current network", values: events.map((e) => e.unserved), cls: "" }, { name: "with the portfolio", values: events.map((e) => e.after), cls: "after" }], demand)}
        <p class="legend-inline small"><span style="color:var(--accent)">━</span> current network · <span style="color:var(--add)">━</span> with the portfolio — share of events whose loss exceeds a value</p>
      </div>
      <div class="box"><h3>Greedy rounds</h3><ol class="steps">${steps}</ol></div>
      <div class="box">
        <h3>Candidate projects on their own</h3>
        <p class="muted small">Gain = reduction of expected unserved pallets/day over the planning events; lead = change of the mean lead time of the intact network. Hover a row to see the project on the map.</p>
        <table><thead><tr><th>Project</th><th class="num">¥B</th><th class="num">Gain</th><th class="num">per ¥B</th><th class="num">Lead</th><th></th></tr></thead><tbody>
          ${projects.map((p) => `<tr class="clickable${S.project === p.id ? " active" : ""}" data-project="${p.id}" title="${esc(p.note)}"><td>${esc(p.name)}</td><td class="num">${fmt(p.cost)}</td><td class="num">${fmt(p.gain, 1)}</td><td class="num">${fmt(p.gain_per_billion_yen, 3)}</td><td class="num">${signed(p.kpi.lead_mean - baseLead, 1)}</td><td>${label(p.id)}</td></tr>`).join("")}
        </tbody></table>
      </div>`;
    for (const tr of panel.querySelectorAll("tr[data-project]")) {
      tr.addEventListener("mouseenter", () => highlightProject(tr.dataset.project));
      tr.addEventListener("mouseleave", () => highlightProject(S.project));
      tr.addEventListener("click", () => {
        S.project = S.project === tr.dataset.project ? null : tr.dataset.project;
        history.replaceState(null, "", S.project ? `#plan/${S.project}` : "#plan");
        for (const r of panel.querySelectorAll("tr[data-project]")) r.classList.toggle("active", r.dataset.project === S.project);
        highlightProject(S.project);
      });
    }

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
      const p = byId.get(id);
      if (!p) return;
      for (const [u, v] of p.lanes) {
        const l = u === "SRC" ? null : laneIndex.get(laneKey(u, v));
        if (l) map.lane(l, "selected");
        else map.ring(siteIndex.get(v), esc(p.name));
      }
    }
    highlightProject(S.project);
    map.legend([
      ["var(--add)", "in the portfolio"],
      ["var(--conflict)", "conflicts with it"],
      ["var(--proposed)", "other candidates"],
      ["var(--iso)", "stock or plant project", "◯"],
    ]);
  }

  // ------------------------------------------------------------------ Engine

  function renderEngine() {
    const E = D.engine, M = D.meta, P = D.plan;
    const parts = E.parts_us_median;
    const partName = { max_flow: "max flow (capacity layer)", sssp: "shortest paths (time layer)", connectivity: "connectivity (time layer)", kpi: "KPI update", total: "total per evaluation" };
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
        <p class="muted small">Every evaluation branches the network, applies the event, moves three persistent indexes to the branch with <code>at()</code> and updates the KPIs from <code>Paths.diff</code>. Nothing is copied: versions share structure.</p>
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
        <table><thead><tr><th>Part</th><th class="num">All</th><th class="num">Paired</th><th class="num">Scratch</th><th class="num">Speed-up</th></tr></thead><tbody>${partRows}</tbody></table>
        <p class="small muted">Applying an event (branch, edits, commit of both layers): ${fmt(E.apply_us_median, 1)} µs median. 95th percentile of an incremental evaluation: ${fmt(E.incremental_us_p95, 1)} µs. Flow repairs reused the previous minimum cut ${fmt(E.reused_cut)} times; shortest paths relabelled ${fmt(E.changed_labels)} nodes in total.</p>
      </div>
      <div class="box"><h3>How the indexes updated</h3>${modes}
        <p class="muted small">A rebuild is the index's own decision when an incremental repair would cost more (or is unsupported); the reason is recorded in its statistics.</p></div>
      <div class="box"><h3>Where the time went</h3>
        <table><tbody>${stages.map(([n, s]) => `<tr><td>${esc(n)}</td><td class="bar-cell" style="width:45%"><i style="width:${(s / smax) * 100}%;background:color-mix(in srgb, var(--accent) 45%, transparent)"></i><span>${fmt(s, 2)} s</span></td></tr>`).join("")}</tbody></table>
      </div>
      <div class="box"><h3>Run it yourself</h3>
        <pre><code>git clone https://github.com/yoichiozaki/chronograph &amp;&amp; cd chronograph
uv build --wheel --out-dir dist                  # builds the Rust extension
uv venv .venv &amp;&amp; uv pip install --python .venv dist/chronograph_vg-*.whl
PYTHONPATH=examples .venv/bin/python -m resilience_lab --out report.json
PYTHONPATH=examples .venv/bin/python -m resilience_lab --help   # seed, events, budget, …</code></pre>
        <p class="muted small">Parameters of this report: seed ${esc(M.params.seed)}, ${fmt(M.params.events)} events, ${fmt(M.params.quarter_events)} per quarter, ${fmt(M.params.plan_events)} for planning, budget ¥${fmt(P.budget)}B, every ${fmt(M.params.check_every)}th main evaluation recomputed.</p></div>`;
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
    s += `<text class="muted" x="${px0 - 10}" y="${py + 22}">${fmt(projects)} project branches, ${fmt(P.plan_events)} event branches each</text>`;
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
