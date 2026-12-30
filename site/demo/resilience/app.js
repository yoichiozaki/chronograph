// Resilience Lab viewer: renders data.json (written by examples/resilience_lab) as an interactive
// map and panels, and plays its replays (timeline.js, player.js). No dependencies; every number
// shown comes from the report.
import { watchFrames } from "../frames.js";
import { $, esc, fmt, laneKey, KIND_LABEL, YEAR_NAME } from "./components.js";
import { createMap } from "./map.js";
import { createPlayback } from "./playback.js";
import { replayTab } from "./replay.js";
import { eventsTab } from "./events.js";
import { riskTab } from "./risk.js";
import { annualTab } from "./annual.js";
import { historyTab } from "./history.js";
import { planTab } from "./plan.js";
import { familiesTab } from "./families.js";
import { engineTab } from "./engine.js";
import { checkFormat, readReport } from "./report.js";
import * as T from "./timeline.js";

// Views with a time axis; the others show one still picture.
const TIMED = new Set(["replay", "events", "history", "plan"]);

document.addEventListener("DOMContentLoaded", () => {
  const panel = $("panel");
  fetch("data.json", { cache: "no-cache" })
    .then((r) => {
      if (!r.ok) throw new Error(`data.json: HTTP ${r.status}`);
      return r.text();
    })
    .then((text) => init(checkFormat(readReport(text)), panel))
    .catch((err) => {
      panel.innerHTML = `<div class="box"><h2>Could not load the report</h2><p>${esc(err.message)}</p>
          <p class="muted small">Generate it with <code>python scripts/resilience_data.py</code>.</p></div>`;
      $("provenance").textContent = "";
    });
});

function init(D, panel) {
  const S = { tab: "replay", scenario: null, event: null, quarter: 0, lane: null, project: null, kind: "all", sort: "loss", lossOnly: false, opener: null };
  const sites = D.geo.sites.map((r, i) => ({ i, id: r[0], kind: r[1], pref: r[2], lat: r[3], lon: r[4], demand: r[5] }));
  const siteIndex = new Map(sites.map((s) => [s.id, s]));
  const lanes = D.geo.lanes.map((l, i) => ({ ...l, i, present: l.capacity != null }));
  const laneIndex = new Map(lanes.map((l) => [laneKey(l.u, l.v), l]));
  const networks = T.networks(D);
  const c = Object.fromEntries(D.events.columns.map((n, i) => [n, i]));
  const events = D.events.rows.map((r) => ({
    id: r[c.id], kind: r[c.kind], label: r[c.label], severity: r[c.severity], fp: r[c.footprint],
    unserved: r[c.unserved], isolated: r[c.isolated], lead: r[c.lead_mean], within: r[c.within_day],
    failed: r[c.failed], degraded: r[c.degraded], outages: r[c.outages], isoPoints: r[c.isolated_points],
    localFailed: r[c.local_failed], localDegraded: r[c.local_degraded], after: r[c.unserved_after], cached: !!r[c.cached],
    lost: r[c.lost], lostAfter: r[c.lost_after], shortDays: r[c.short_days],
  }));
  const eventById = new Map(events.map((e) => [e.id, e]));
  const quarterByVid = new Map(D.quarters.map((q) => [q.version_id, q.label]));
  S.event = [...events].sort((a, b) => b.unserved - a.unserved || a.id - b.id)[0].id;
  S.quarter = D.quarters.length - 1;
  // Lanes only the network with the plan has: the new ones of its projects.
  const chosen = new Set(D.plan.portfolio);
  const planLanes = D.plan.projects.filter((p) => chosen.has(p.id)).flatMap((p) => p.lanes).map(([u, v]) => laneIndex.get(laneKey(u, v))).filter((l) => l && !l.present);
  const scenarios = [
    ...D.replay.featured.map((id) => ({ id: eventById.get(id).kind, event: id, name: KIND_LABEL[eventById.get(id).kind] })),
    ...D.replay.years.map((y) => ({ id: y.id, year: y, name: YEAR_NAME[y.id] ?? y.id })),
  ];
  S.scenario = scenarios[0]?.id;
  const routed = Object.keys(D.replay.events).length; // single events with goods in the report
  const model = { D, S, sites, siteIndex, lanes, laneIndex, networks };
  const map = createMap({ ...model, panel, quarterByVid });
  const playback = createPlayback({ ...model, map, events, planLanes }, () => views[S.tab]);
  const { player } = playback;
  const view = { ...model, panel, map, playback, player, events, eventById, routed, go };
  const views = {
    replay: replayTab({ ...view, scenarios }),
    events: eventsTab(view),
    risk: riskTab(view),
    annual: annualTab(view),
    history: historyTab({ ...view, renew }),
    plan: planTab(view),
    families: familiesTab(view),
    engine: engineTab(view),
  };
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

  // Hash routes: #replay/<scenario>, #events/<id>, #risk, #annual, #history/<quarter index>, #plan, #plan/<project>, #families, #engine.
  function route(hash) {
    const [tab, arg] = hash.replace(/^#/, "").split("/");
    const number = /^\d+$/.test(arg) ? Number(arg) : null;
    if (tab === "replay" && scenarios.some((s) => s.id === arg)) S.scenario = arg;
    if (tab === "events" && eventById.has(number)) {
      views.events.open(number);
    }
    if (tab === "history" && D.quarters[number]) S.quarter = number;
    if (tab === "plan") S.project = arg && D.plan.projects.some((p) => p.id === arg) ? arg : null;
    show(Object.hasOwn(views, tab) ? tab : "replay");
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
    renew(views[tab].render);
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
      `<b>${fmt(D.risk.events)}</b> simulated ${D.risk.events === 1 ? "disaster" : "disasters"}`,
      `<b>${fmt(a.before.eal)} → ${fmt(a.after.eal)}</b> pallet-days lost a year with the plan`,
      `<b>${fmt(D.engine.snapshots)}</b> snapshots`,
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
}
