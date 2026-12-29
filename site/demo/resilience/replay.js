import * as claims from "./claims.js";
import { $, esc, fmt, KIND_LABEL, YEAR_NAME } from "./components.js";
import * as T from "./timeline.js";

export function replayTab({ D, S, panel, map, playback, player, scenarios, events, eventById, routed, go }) {
  const { eventTimeline, timelineOf, sceneOf, paintReplay } = playback;
  let chapters;

  // The figures that change while time passes, on both networks.
  function liveTable(rows) {
    return `<div class="wide"><table class="live"><thead><tr><th></th><th class="num" data-column="now">Today's network</th><th class="num" data-column="plan">With the plan</th></tr></thead><tbody>
      ${rows.map(([key, label, unit]) => `<tr><th scope="row">${label} <span class="muted">${unit}</span></th><td class="num" data-live="now.${key}"></td><td class="num" data-live="plan.${key}"></td></tr>`).join("")}</tbody></table></div>`;
  }

  function showLive(where) {
    const timeline = player.timeline;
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
    const costly = timeline.strikes.flatMap((s) => s.events).filter((x) => x.lost > 0).length;
    const intro = year
      ? `${T.plural(year.events.length, "event")} on the days they strike, ${fmt(costly)} of which cost deliveries. ${claims.yearText(year, D.replay.simulated)}`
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
          ${claims.mapText(timeline, routed, D.meta.params).map((x) => `<li>${x}</li>`).join("")}
          ${year ? `<li><b>Seasons</b> only decide when an event comes (typhoons in late summer, snow in winter); how often it comes are the rates of the <a href="#annual">Annual</a> view.</li>` : `<li>Any of the ${fmt(events.length)} simulated events can be replayed in the <a href="#events/${e.id}">Events</a> view.</li>`}
        </ul>
        <h3>What is computed</h3>
        <p class="small muted">${claims.replayText(timeline, D.replay.work)}</p>
      </div>`;
    for (const b of panel.querySelectorAll("[data-scenario]")) b.addEventListener("click", () => go("replay", b.dataset.scenario));
    player.load(timeline, { play: true });
    map.fly(year ? null : sceneOf(e));
  }

  // How the losses of the simulated years are spread, with the years that can be replayed. Each has its name
  // above the bar that counts it, one above the other if several fall into the same bin.
  function yearsBox() {
    const Y = D.replay.simulated, names = Y.edges.map(() => []);
    for (const y of D.replay.years) names[Y.edges.findLastIndex((e) => e <= y.added_up[0])].push((YEAR_NAME[y.id] ?? y.id).split(" ")[0]);
    const LINE = 14, W = 440, H = 98 + LINE * Math.max(...names.map((x) => x.length)), B = 30, n = Y.edges.length, bw = (W - 8) / n;
    const max = Math.max(...Y.histogram.flat()), height = (c) => (c / max) * 86;
    const short = (x) => (x >= 1000 ? `${x / 1000}k` : String(x));
    let out = `<svg class="chart" viewBox="0 0 ${W} ${H + B}" role="img" aria-label="Simulated years by the pallet-days they lose, on today's network and with the plan">`;
    out += `<line class="axis" x1="4" x2="${W - 4}" y1="${H}" y2="${H}"/>`;
    Y.histogram.forEach((counts, j) => counts.forEach((c, i) => {
      const h = height(c), x = 6 + i * bw + j * (bw / 2 - 2);
      out += `<rect class="bar${j ? " after" : ""}" x="${x}" y="${H - h}" width="${bw / 2 - 4}" height="${h}"><title>${fmt(c)} years lose ${fmt(Y.edges[i])}${i + 1 < n ? `–${fmt(Y.edges[i + 1])}` : " or more"}${j ? " with the plan" : ""}</title></rect>`;
    }));
    Y.edges.forEach((e, i) => (out += `<text x="${6 + i * bw}" y="${H + 13}" text-anchor="${i ? "middle" : "start"}">${short(e)}</text>`));
    names.forEach((list, i) => list.forEach((name, k) => {
      out += `<text class="val" x="${6 + i * bw + bw / 4}" y="${H - height(Y.histogram[0][i]) - 5 - LINE * (list.length - 1 - k)}" text-anchor="middle">${esc(name)}</text>`;
    }));
    out += `<text x="${W / 2}" y="${H + B - 2}" text-anchor="middle">pallet-days lost in a year (bin edges) — number of simulated years</text></svg>`;
    return `<div class="box"><h3>How bad is a year?</h3>
      <p class="muted small">${claims.yearsText(Y, [D.annual.before.eal, D.annual.after.eal])}</p>
      ${out}<p class="legend-inline small"><span style="color:var(--accent)">■</span> today's network · <span style="color:var(--add)">■</span> with the plan</p></div>`;
  }

  return { render: renderReplay, paint: paintReplay, frame: showLive };
}
