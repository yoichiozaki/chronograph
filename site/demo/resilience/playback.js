import { esc, fmt, siteName } from "./components.js";
import { Player } from "./player.js";
import * as T from "./timeline.js";

export function createPlayback({ D, S, map, sites, siteIndex, lanes, networks, events, planLanes }, activeView) {
  const player = new Player(D, map, {
    paint(scene) {
      activeView().paint?.(scene);
      if (S.lane != null) lanes[S.lane].el.classList.add("selected");
    },
    frame: (where) => activeView().frame?.(where),
  });
  map.onView = () => player.render();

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
    map.reset(networks[network]);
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

  return { player, paintGoods, paintReplay, timelineOf, eventTimeline, sceneOf };
}
