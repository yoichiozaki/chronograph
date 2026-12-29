export {
  $, esc, fmt, fmt1, pct, signed, change, laneKey, siteName, laneName, kindLabel,
  KINDS, KIND_LABEL, YEAR_NAME, stat, none, twoNetworks, exceedance,
};

const KINDS = ["earthquake", "typhoon", "snow", "flood"];
const KIND_LABEL = { earthquake: "Earthquake", typhoon: "Typhoon", snow: "Snow", flood: "Flood" };

const $ = (id) => document.getElementById(id);
const esc = (s) =>
  String(s).replace(/[&<>"']/g, (c) => ({ "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;", "'": "&#39;" })[c]);
const fmt = (n, d = 0) =>
  n == null || Number.isNaN(n)
    ? "–"
    : (typeof n === "bigint" ? n : Number(n)).toLocaleString("en-US", { minimumFractionDigits: d, maximumFractionDigits: d });
/** With a decimal only if it has one: a median can lie halfway between two counts. */
const fmt1 = (n) => fmt(n, n % 1 ? 1 : 0);
const pct = (x, d = 1) => (x == null ? "–" : `${(x * 100).toFixed(d)}%`);
const signed = (x, d = 0) => `${x > 0 ? "+" : x < 0 ? "−" : "±"}${fmt(Math.abs(x), d)}`;
/** The relative change of a value: ±0% if there was nothing that could change. */
const change = (before, after) => `${signed(before ? ((after - before) / before) * 100 : 0)}%`;
const laneKey = (u, v) => (u <= v ? `${u}|${v}` : `${v}|${u}`);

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

const YEAR_NAME = { typical: "Typical year", bad: "Bad year", disaster: "Disaster year" };

const stat = (value, label, sub) =>
  `<div class="stat"><b>${value}</b><span>${esc(label)}${sub ? ` · ${esc(sub)}` : ""}</span></div>`;

/** The place of a chart or a table of losses if there are none. */
const none = (text) => `<p class="small">${text}</p>`;
const twoNetworks = (text) => `<p class="legend-inline small"><span style="color:var(--accent)">━</span> current network · <span style="color:var(--add)">━</span> with the portfolio — ${text}</p>`;

// Share of events whose loss exceeds x, on a log x axis of at least one decade.
function exceedance(series) {
  const W = 440, H = 170, L = 38, B = 30, T = 8;
  const xmax = Math.max(...series.flatMap((s) => s.values));
  if (!(xmax > 0)) return none("No event of the main sample costs a delivery.");
  const decades = Math.max(1, Math.log10(xmax));
  const lx = (v) => L + (Math.log10(Math.max(v, 1)) / decades) * (W - L - 8);
  const ymax = Math.max(...series.map((s) => s.values.filter((v) => v > 0).length / s.values.length));
  const ly = (p) => T + (1 - p / ymax) * (H - T - B);
  // Enough digits that one event of many is not 0%.
  const digits = Math.max(0, Math.ceil(-Math.log10(ymax)) - 1);
  let out = `<svg class="chart" viewBox="0 0 ${W} ${H}" role="img" aria-label="Loss exceedance curve">`;
  out += `<line class="axis" x1="${L}" x2="${W - 8}" y1="${H - B}" y2="${H - B}"/><line class="axis" x1="${L}" x2="${L}" y1="${T}" y2="${H - B}"/>`;
  for (let e = 0; 10 ** e <= Math.max(10, xmax); e++) {
    out += `<text x="${lx(10 ** e)}" y="${H - B + 13}" text-anchor="middle">${fmt(10 ** e)}</text>`;
  }
  for (const p of [0, ymax / 2, ymax]) out += `<text x="${L - 4}" y="${ly(p) + 3}" text-anchor="end">${pct(p, p && digits)}</text>`;
  out += `<text x="${(L + W) / 2}" y="${H - 2}" text-anchor="middle">unserved pallets/day (log scale) — share of events that lose more (${fmt(series[0].values.length)} in all)</text>`;
  for (const s of series) {
    const v = s.values.filter((x) => x > 0).sort((a, b) => a - b);
    const N = s.values.length;
    if (!v.length) continue;
    let d = `M${lx(1)},${ly(v.length / N)}`;
    v.forEach((x, i) => (d += ` H${lx(x)} V${ly((v.length - i - 1) / N)}`));
    out += `<path class="line ${s.cls || ""}" d="${d}"><title>${esc(s.name)}</title></path>`;
  }
  return `${out}</svg>${twoNetworks("share of events whose loss exceeds a value")}`;
}
