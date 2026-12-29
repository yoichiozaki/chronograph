import { watchFrames } from "../frames.js";
import * as claims from "./claims.js";
import { $, esc, fmt, laneName, pct, signed, siteName, stat, KINDS, KIND_LABEL } from "./components.js";
import * as T from "./timeline.js";

export function eventsTab({ D, S, panel, map, playback, player, sites, lanes, events, eventById, routed }) {
  const { eventTimeline, sceneOf, paintReplay } = playback;
  const TRUNK = new Set(["road", "fixed", "sea"]);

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

  // A link to an event shows that event: drop the filters that would hide it.
  function open(id) {
    S.event = id;
    const e = eventById.get(id);
    if (!passesKind(e)) S.kind = "all";
    if (!passesLoss(e)) S.lossOnly = false;
  }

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
        · ${claims.coarseText(routed, D.meta.params)}`}</p>
      <div class="stats">
        ${stat(fmt(e.unserved), "unserved pallets/day", `${pct(e.unserved / N.demand, 2)} of demand`)}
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
    map.wireLaneLinks($("event-detail"));
    watchFrames($("event-detail"));
    $("zoom-event").addEventListener("click", () => map.fly(sceneOf(e)));
    player.load(eventTimeline(id), { play: true });
    map.fly(sceneOf(e));
  }

  return { render: renderEvents, paint: paintReplay, open };
}
