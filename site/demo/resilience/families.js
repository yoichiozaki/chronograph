import { esc, fmt, fmt1, kindLabel, pct, signed, siteName, stat, KIND_LABEL } from "./components.js";
import * as T from "./timeline.js";

export function familiesTab({ D, panel, map, lanes, eventById, go }) {
  const { laneLinks, wireLaneLinks } = map;

  // Rows of two bars (one commodity, product families) on one scale, with the gap.
  function familyBars(rows) {
    const max = Math.max(1e-9, ...rows.flatMap((r) => [r.single, r.multi]));
    return `<div class="wide"><table><thead><tr><th>Event</th><th class="num">one commodity</th><th class="num">families</th><th class="num">gap</th><th class="bars"><span class="sr">bars</span></th></tr></thead><tbody>
      ${rows.map((r) => `<tr class="clickable" data-event="${r.id}"><td><a href="#events/${r.id}">${r.label}</a></td><td class="num">${fmt(r.single)}</td><td class="num">${fmt1(r.multi)}</td>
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
          ${stat(`${fmt(s.worse)} / ${fmt(s.events)}`, "events worse under families", `the largest gap is ${fmt1(s.max_gap)} pallets/day (${pct(s.max_gap / demand, 1)} of demand)`)}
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
        ${gapRows.map((r) => `<tr class="clickable" data-event="${r.id}"><td><a href="#events/${r.id}">${label(r.id)}</a></td>${F.families.map((f) => `<td class="num">${fmt1(r.families[f.id])}</td>`).join("")}<td class="num">${fmt(r.single)}</td></tr>`).join("") || `<tr><td colspan="${F.families.length + 2}" class="muted">No event is worse under families.</td></tr>`}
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
          (${fmt(sol.seconds_total, 1)} s in all, the longest ${fmt(sol.seconds_max, 2)} s), ${fmt1(sol.rounds_median)} pricing ${sol.rounds_median === 1 ? "round" : "rounds"}, ${fmt1(sol.columns_median)} paths and ${fmt1(sol.rows_median)} rows in the master problem (medians).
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

  return { render: renderFamilies };
}
