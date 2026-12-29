import { watchFrames } from "../frames.js";
import { $, esc, fmt, kindLabel, laneKey, laneName, siteName } from "./components.js";
import * as T from "./timeline.js";

const SVGNS = "http://www.w3.org/2000/svg";
const K = 100; // map units per degree of latitude
const LAT0 = 46;
const LON0 = 128;
const COS = Math.cos((37.5 * Math.PI) / 180);
const LABELS = ["Hokkaido", "Miyagi", "Tokyo", "Niigata", "Aichi", "Osaka", "Hiroshima", "Kochi", "Fukuoka", "Kagoshima", "Okinawa"];
const rad = (deg) => (deg * Math.PI) / 180;

function svg(tag, attrs, parent) {
  const e = document.createElementNS(SVGNS, tag);
  for (const [k, v] of Object.entries(attrs || {})) if (v != null) e.setAttribute(k, v);
  if (parent) parent.appendChild(e);
  return e;
}

export function createMap({ D, S, panel, sites, siteIndex, lanes, laneIndex, networks, quarterByVid }) {
  const root = $("map");
  const inset = D.geo.inset;
  let network = null; // the one on the map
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
    l.el = svg("line", geom, gLane);
    l.hit = svg("line", { ...geom, "data-lane": l.i }, gHit);
  }
  const radius = { point: 4.2, depot: 6.5, hub: 9.5 };
  for (const kind of ["point", "depot", "hub"]) {
    for (const s of sites) {
      if (s.kind !== kind) continue;
      s.el = svg("circle", { cx: s.x, cy: s.y, r: radius[kind], "data-site": s.i }, gSite);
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
    if (t.dataset.lane != null) return laneTip(lanes[Number(t.dataset.lane)], network);
    if (t.dataset.site != null) return siteTip(sites[Number(t.dataset.site)], network);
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

  Object.assign(api, {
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
    /** Draws a network and nothing else. */
    reset(next = networks.now) {
      if (next !== network) tip.hidden = true; // it told of the other one
      network = next;
      for (const l of lanes) {
        const absent = network.lanes[l.i].capacity == null ? " absent" : "";
        l.el.setAttribute("class", `lane ${l.kind}${absent}`);
        l.el.removeAttribute("style");
        l.hit.setAttribute("class", `lane hit${absent}`);
      }
      for (const s of sites) {
        const { present, production } = network.sites[s.i];
        s.el.setAttribute("class", `site ${s.kind}${present ? "" : " absent"}${production ? " plant" : ""}`);
      }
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
      l.hit.classList.remove("absent");
    },
    laneStyle(l, style) {
      Object.assign(l.el.style, style);
    },
    site(s, cls) {
      s.el.classList.add(cls);
      s.el.classList.remove("absent");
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
    inspect: inspectLane,
    laneLinks,
    wireLaneLinks,
  });

  function laneTip(l, network) {
    const { capacity, minutes } = network.lanes[l.i];
    // These are the cuts of today's network.
    const crit = network === networks.now && l.critical[0] ? `<br>in every minimum cut of ${T.plural(l.critical[0], "event")}` : "";
    const cap = capacity == null ? `not in the ${esc(network.name)}` : `${fmt(capacity)} pallets/day · ${fmt(minutes)} min`;
    return `<b>${esc(laneName(l.u, l.v))}</b><br>${esc(kindLabel(l.kind))} · ${cap}${crit}<br><span style="opacity:.75">click for history</span>`;
  }

  function siteTip(s, network) {
    const { present, demand, production } = network.sites[s.i];
    const kind = s.kind === "point" ? `delivery point · ${fmt(demand)} pallets/day` : s.kind === "hub" ? "regional hub" : "depot";
    return `<b>${esc(siteName(s.id))}</b><br>${kind}${production ? `<br>plant: ${fmt(production)} pallets/day` : ""}${present ? "" : `<br>not in the ${esc(network.name)}`}`;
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
        <div class="stat"><b>${l.present ? fmt(l.capacity) : "–"}</b><span>capacity now, pallets/day</span></div>
        <div class="stat"><b>${l.present ? fmt(l.minutes) : "–"}</b><span>transit now, minutes</span></div>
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

  api.reset();
  return api;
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
