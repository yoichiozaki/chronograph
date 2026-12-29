import * as claims from "./claims.js";
import { change, esc, fmt, none, pct, stat, twoNetworks, KINDS, KIND_LABEL } from "./components.js";

export function annualTab({ D, panel, map, siteIndex }) {
  // The hub that stands for each region on the map (the annual figures are by hazard and region).
  const REGION_HUB = { Hokkaido: "Hokkaido", Tohoku: "Miyagi", Kanto: "Tokyo", Chubu: "Aichi", Kinki: "Osaka", Chugoku: "Hiroshima", Shikoku: "Ehime", Kyushu: "Fukuoka", Okinawa: "Okinawa" };
  const REGIONS = [...Object.keys(REGION_HUB), "Japan"];

  // Lost pallet-days against the return period (years between events that lose at least as much),
  // both on log scales, as steps from each sampled event's annual exceedance rate.
  function returnChart(series) {
    const W = 440, H = 190, L = 50, B = 34, T = 8, R = 10;
    const pts = series.map((s) => s.curve.map(([x, rate]) => [1 / rate, x]).reverse());
    const all = pts.flat();
    if (!all.length) return none("No event of the sample costs a delivery.");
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
      if (!p.length) return;
      let d = `M${sx(p[0][0])},${sy(p[0][1])}`;
      for (let i = 1; i < p.length; i++) d += ` H${sx(p[i][0])} V${sy(p[i][1])}`;
      out += `<path class="line ${series[j].cls || ""}" d="${d}"><title>${esc(series[j].name)}</title></path>`;
    });
    return `${out}</svg>${twoNetworks("an event losing at least this much happens once in so many years on average")}`;
  }

  // Rows of two bars (before and after) with a label; values share one scale.
  function pairBars(rows, unit) {
    if (!rows.length) return none("No event of the sample costs a delivery.");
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
    const maxSampled = Math.max(0, ...B.curve.map((p) => p[0]));
    const rateRows = [...A.rates].sort((a, b) => KINDS.indexOf(a.kind) - KINDS.indexOf(b.kind) || REGIONS.indexOf(a.region) - REGIONS.indexOf(b.region) || a.area.localeCompare(b.area));
    panel.innerHTML = `
      <div class="box">
        <h2>What does a year of hazards cost?</h2>
        <p class="muted small">Expected annual loss (EAL): the demand left unserved while an event's damage is repaired, in pallet-days, times how often such events happen.
          The frequencies are <b>illustrative</b> annual rates per hazard and region (below), not a hazard assessment.
          Estimated on a stratified sample, independent of the one that the planner used, of ${claims.sampleText(smp)}</p>
        <div class="stats">
          ${stat(claims.estimate(B.eal, B.eal_se), "EAL now", `pallet-days per year${B.eal_se == null ? ", standard error unknown" : " ± standard error"}`)}
          ${stat(claims.estimate(F.eal, F.eal_se), "EAL with the plan", change(B.eal, F.eal))}
          ${stat(fmt(B.loss_events_per_year, 1), "events per year with a loss", `of ${fmt(smp.events_per_year, 1)} modelled`)}
          ${stat(`${fmt(B.return_levels["100"])} → ${fmt(F.return_levels["100"])}`, "100-year loss", "pallet-days, one event")}
        </div>
        ${returnChart([{ name: "current network", curve: B.curve, cls: "" }, { name: "with the portfolio", curve: F.curve, cls: "after" }])}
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

  return { render: renderAnnual };
}
