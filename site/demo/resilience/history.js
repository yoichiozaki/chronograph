import { esc, fmt, laneKey, laneName, signed, siteName } from "./components.js";
import * as T from "./timeline.js";

export function historyTab({ D, S, panel, map, playback, player, siteIndex, laneIndex, networks, renew }) {
  const { timelineOf, paintGoods } = playback;

  function renderHistory() {
    const timeline = timelineOf("quarters", () => T.quarterTimeline(D));
    player.load(timeline, { clock: timeline.segments[S.quarter].start });
  }

  function paint(scene) {
    S.quarter = scene.index;
    history.replaceState(null, "", `#history/${S.quarter}`);
    renew(drawQuarter, { preventScroll: true });
    paintGoods(scene.goods);
  }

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
        ${changes || `<p class="small">The generated network, with ${fmt(networks.quarters[0].sites.filter((s) => s.present).length)} sites.</p>`}
      </div>`;
    map.wireLaneLinks(panel);

    map.reset(networks.quarters[S.quarter]);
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

  return { render: renderHistory, paint };
}
