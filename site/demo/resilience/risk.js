import * as claims from "./claims.js";
import { esc, fmt, kindLabel, none, pct, siteName, stat } from "./components.js";
import * as T from "./timeline.js";

export function riskTab({ D, panel, map, siteIndex, lanes }) {
  const { laneLinks, wireLaneLinks } = map;
  const BUCKETS = ["none", "≤0.5%", "≤1%", "≤2%", "≤5%", "≤10%", "≤20%", ">20%"];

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

  function renderRisk() {
    const R = D.risk, demand = D.network.demand, st = R.structure;
    // Expected values are rounded: those of rare events can be 0.
    const crit = lanes.filter((l) => l.critical[0] > 0).sort((a, b) => b.critical[1] - a.critical[1] || b.critical[0] - a.critical[0]);
    const top = crit.slice(0, 12);
    const maxC = top[0]?.critical[1] || 1;
    const iso = Object.entries(R.isolation_by_pref).sort((a, b) => b[1] - a[1]).slice(0, 10);
    const maxIso = iso[0]?.[1] || 1;
    const depots = st.articulation_points.filter((s) => s.startsWith("depot:"));
    const cores = Object.entries(st.hub_cores).filter(([, k]) => k === st.degeneracy).map(([h]) => siteName(h));
    panel.innerHTML = `
      <div class="box">
        <h2>How much demand does a disaster cut off?</h2>
        <p class="muted small">${T.plural(R.events, "equally likely event")} applied to the current network (${esc(D.quarters.at(-1).label)}).
          Unserved demand is the shortfall of the maximum flow from the plants to the delivery points, in pallets per day, on the day of the event;
          lost pallet-days add it up over the event's recovery (see the Annual tab for frequencies).</p>
        <div class="stats">
          ${stat(fmt(R.expected_unserved, 1), "expected unserved", `${pct(R.expected_unserved / demand, 2)} of demand`)}
          ${stat(fmt(R.p95_unserved), "95th percentile")}
          ${stat(fmt(R.p99_unserved), "99th percentile")}
          ${stat(fmt(R.max_unserved), "worst event", `${pct(R.max_unserved / demand, 1)} of demand`)}
          ${stat(pct(R.share_with_loss, 1), "events with any loss")}
          ${stat(fmt(R.expected_isolated, 1), "expected cut off", "no route at all")}
          ${stat(fmt(R.expected_lost), "expected lost pallet-days", "per event, until repaired")}
        </div>
        ${histogram([{ name: "events", values: R.histogram }], BUCKETS)}
      </div>
      <div class="box">
        <h3>Critical lanes</h3>
        <p class="muted small">Lanes in <em>every</em> minimum cut when an event leaves capacity short (cut-off demand excluded): the minimal cut (closest to the plants) and the maximal one (closest to the customers, found on a reversed copy of the capacity layer) both contain them, so more capacity on any of them delivers more.
          The shortfall is split evenly over them. ${claims.cutsText(R.criticality)}${top.length ? " Click a lane for its history." : ""}</p>
        ${top.length ? `<div class="wide"><table><thead><tr><th>Lane</th><th class="num">Capacity</th><th class="num">Events</th><th>Expected shortfall</th></tr></thead><tbody>
        ${top.map((l) => `<tr class="clickable" data-lane="${l.i}"><td>${laneLinks([[l.u, l.v]])} <span class="muted small">${esc(kindLabel(l.kind))}</span></td>
          <td class="num">${fmt(l.capacity)}</td><td class="num">${fmt(l.critical[0])}</td>
          <td class="bar-cell"><i style="width:${(l.critical[1] / maxC) * 100}%"></i><span>${fmt(l.critical[1], 2)}</span></td></tr>`).join("")}
        </tbody></table></div>` : R.criticality.shortfall_events ? none("No trunk or depot lane is one of them.") : ""}
      </div>
      <div class="box">
        <h3>Where customers get cut off</h3>
        <p class="muted small">Expected demand per event with no route from any plant, by prefecture (the map's bubbles).</p>
        ${iso.length ? `<div class="wide"><table><tbody>${iso.map(([p, v]) => `<tr><td>${esc(p)}</td><td class="bar-cell"><i style="width:${(v / maxIso) * 100}%"></i><span>${fmt(v, 1)}</span></td></tr>`).join("")}</tbody></table></div>` : none("No event of the main sample cuts a customer off.")}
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

  return { render: renderRisk };
}
