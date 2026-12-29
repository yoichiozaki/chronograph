import * as claims from "./claims.js";
import { esc, fmt, pct, stat } from "./components.js";
import * as T from "./timeline.js";

export function engineTab({ D, panel, map }) {
  function renderEngine() {
    const E = D.engine, M = D.meta;
    const parts = E.parts_us_median;
    const partName = { max_flow: "max flow (capacity layer)", sssp: "shortest paths (time layer)", connectivity: "fragments (derived; scratch: connectivity index)", kpi: "KPI update", total: "total per evaluation" };
    const rec = E.recovery, chainModes = rec.modes, frag = E.fragments, played = D.replay.work;
    const partRows = Object.entries(parts)
      .map(([k, v]) => `<tr${k === "total" ? ' style="font-weight:700"' : ""}><td>${partName[k]}</td><td class="num">${fmt(v.incremental, 1)}</td><td class="num">${fmt(v.paired, 1)}</td><td class="num">${fmt(v.fresh, 1)}</td><td class="num">${v.paired ? `${fmt(v.fresh / v.paired, 1)}×` : "–"}</td></tr>`)
      .join("");
    const modes = Object.entries(E.modes)
      .map(([name, m]) => {
        const inc = m.incremental || 0, reb = m.rebuild || 0, tot = inc + reb;
        const reasons = Object.entries(E.reasons[name] || {}).map(([r, n]) => `<li>${esc(r)} — ${fmt(n)}</li>`).join("");
        return `<p class="small"><code>${name}</code>: ${fmt(inc)} incremental, ${fmt(reb)} rebuilt (${pct(reb / tot, 1)})</p>
          <div class="meter"><i class="inc" style="width:${(inc / tot) * 100}%"></i><i class="reb" style="width:${(reb / tot) * 100}%"></i></div>
          ${reasons ? `<ul class="small muted">${reasons}</ul>` : ""}`;
      })
      .join("");
    const stages = Object.entries(M.stages);
    const options = claims.optionsText(M.params);
    const lines = options.flatMap((_, i) => (i % 3 ? [] : [`  ${esc(options.slice(i, i + 3).join(" "))}`]));
    const smax = Math.max(...stages.map(([, s]) => s));
    // An evaluation that reused an outcome is recomputed as well, but has no time of an update to compare.
    const recomputed = fmt(E.checked + E.checked_reused);
    panel.innerHTML = `
      <div class="box">
        <h2>What the engine did</h2>
        <p class="muted small">Every evaluation branches the network, applies the event, moves the flow and path indexes to the branch with <code>at()</code> and updates the KPIs from <code>Paths.diff</code>. Recovery adds a chain of branches per event, and the planner a branch per project and event state. Nothing is copied: versions share structure.</p>
        <div class="stats">
          ${stat(fmt(E.snapshots), "snapshots committed")}
          ${stat(fmt(E.evaluations), "event evaluations")}
          ${stat(fmt(E.merges), "successful three-way merges", T.plural(E.conflicts, "conflict"))}
          ${stat(fmt(E.cache_hits), "digest cache hits")}
          ${stat(`${recomputed} / ${recomputed}`, "recomputed and equal", E.checked_reused ? `${T.plural(E.checked_reused, "cache hit")} among them` : "")}
          ${stat(`${fmt(M.seconds, 1)} s`, "whole pipeline")}
        </div>
        ${versionGraph()}
      </div>
      <div class="box">
        <h3>Incremental update vs recomputation</h3>
        <p class="muted small">Median microseconds. “All” covers every incremental evaluation; the paired columns are ${E.checked === 1 ? "the one of them that was" : `the ${fmt(E.checked)} of them that were`} also recomputed from scratch on the same snapshots — every recomputation matched (the run aborts otherwise).</p>
        <div class="wide"><table><thead><tr><th>Part</th><th class="num">All</th><th class="num">Paired</th><th class="num">Scratch</th><th class="num">Speed-up</th></tr></thead><tbody>${partRows}</tbody></table></div>
        <p class="small muted">Applying an event (branch, edits, commit of both layers): ${fmt(E.apply_us_median, 1)} µs median. 95th percentile of an incremental evaluation: ${fmt(E.incremental_us_p95, 1)} µs. Flow repairs reused the previous minimum cut ${fmt(E.reused_cut)} times; shortest paths relabelled ${fmt(E.changed_labels)} nodes in total.</p>
      </div>
      <div class="box"><h3>How the indexes updated</h3>${modes}
        <p class="muted small">A rebuild is the index's own decision when an incremental repair would cost more (or is unsupported); the reason is recorded in its statistics.
          The connectivity index no longer follows every event: a removal that disconnects a component rebuilds it by design, while the lab only needs the number of fragments,
          which it derives from the nodes <code>Paths.diff</code> reports as cut off (${fmt(frag.derived)} evaluations, ${fmt(frag.labelled)} cut-off nodes labelled in all). The index still follows the main line, the plans and the replayed events,
          and every recomputed evaluation compares the derived count with a fresh index.</p></div>
      <div class="box"><h3>Recovery chains and planning</h3>
        <div class="stats">
          ${stat(fmt(rec.chain_steps), "chain steps", "repairs, each a branch of the day before")}
          ${stat(fmt(rec.candidate_states), "project states", "branches of a plan's own event state")}
          ${stat(fmt(rec.screened), "states screened out", "no project lane across the cut")}
          ${stat(`${fmt(rec.checked)} / ${fmt(rec.checked)}`, "rebuilt from scratch and equal")}
        </div>
        <p class="small"><code>max_flow</code> along the chains and onto project states: ${fmt(chainModes.incremental || 0)} incremental, ${fmt(chainModes.rebuild || 0)} rebuilt (${pct((chainModes.rebuild || 0) / Math.max(1, (chainModes.incremental || 0) + (chainModes.rebuild || 0)), 1)}).
          Repairs and projects only add lanes and capacity, which the index handles incrementally under both policies.</p></div>
      <div class="box"><h3>Replays</h3>
        <div class="stats">
          ${stat(fmt(played.tracks), "timelines", "years and events, each on both networks")}
          ${stat(fmt(played.states), "states", "one commit per day on which something changes")}
          ${stat(`${fmt(played.fresh)} / ${fmt(played.fresh)}`, "recomputed and equal")}
          ${stat(`${fmt(played.seconds, 1)} s`, "with the goods")}
        </div>
        <p class="small">The network of every day is found again with <code>as_of(day)</code>, the next one is reached with <code>apply_diff</code>, and both indexes follow with <code>at()</code>: ${fmt(played.modes.incremental || 0)} incremental, ${fmt(played.modes.rebuild || 0)} rebuilt.
          The goods come from <code>min_cost_flow</code> on every state, which leaves exactly the demand undelivered that <code>max_flow</code> reports.</p></div>
      <div class="box"><h3>Where the time went</h3>
        <div class="wide"><table><tbody>${stages.map(([n, s]) => `<tr><td>${esc(n)}</td><td class="bar-cell" style="width:45%"><i style="width:${(s / smax) * 100}%;background:color-mix(in srgb, var(--accent) 45%, transparent)"></i><span>${fmt(s, 2)} s</span></td></tr>`).join("")}</tbody></table></div>
      </div>
      <div class="box"><h3>Run it yourself</h3>
        <pre><code>git clone https://github.com/yoichiozaki/chronograph &amp;&amp; cd chronograph
uv build --wheel --out-dir dist                  # builds the Rust extension
uv venv .venv &amp;&amp; uv pip install --python .venv dist/chronograph_vg-*.whl
PYTHONPATH=examples .venv/bin/python -m resilience_lab --out report.json \\
${lines.join(" \\\n")}</code></pre>
        <p class="muted small">These are the parameters of this report: the command makes it again, with other timings. <code>--help</code> says what they mean.</p></div>`;
    map.reset();
    map.legend([
      ["var(--edge)", "expressway"],
      ["var(--proposed)", "tunnel/bridge"],
      ["var(--typhoon)", "sea route", "dash"],
      ["var(--accent)", "plant", "dot"],
    ]);
  }

  function versionGraph() {
    const Q = D.quarters, P = D.plan, M = D.meta.params;
    const W = 560, H = 262, y0 = 60, dx = 52;
    let s = `<svg class="vgraph" viewBox="0 0 ${W} ${H}" role="img" aria-label="Version graph">`;
    const xq = (i) => 26 + i * dx;
    for (let i = 0; i < Q.length; i++) {
      const x = xq(i);
      for (let k = -3; k <= 3; k++) s += `<line class="fan" x1="${x}" y1="${y0}" x2="${x + k * 5}" y2="${y0 - 26}"/>`;
      if (i) s += `<line class="edge" x1="${xq(i - 1) + 7}" y1="${y0}" x2="${x - 7}" y2="${y0}"/>`;
      s += `<circle class="node" cx="${x}" cy="${y0}" r="7"><title>${esc(Q[i].label)} · ${esc(Q[i].version_id)}</title></circle>`;
      s += `<text class="muted" x="${x}" y="${y0 + 22}" text-anchor="middle">${esc(Q[i].label.replace(/^20/, "’"))}</text>`;
    }
    s += `<text class="muted" x="${xq(0) - 8}" y="${y0 - 36}">${T.plural(M.quarter_events, "event branch", "event branches")} per quarter (${fmt(M.events)} on the latest)</text>`;
    const last = xq(Q.length - 1);
    const projects = P.projects.length;
    const py = 150, px0 = 40, pdx = (W - 80) / (projects - 1);
    for (let i = 0; i < projects; i++) {
      const x = px0 + i * pdx;
      s += `<line class="edge" x1="${last}" y1="${y0 + 7}" x2="${x}" y2="${py - 6}" opacity=".35"/>`;
      s += `<circle class="node proj" cx="${x}" cy="${py}" r="5"><title>${esc(P.projects[i].name)} · ${esc(P.projects[i].version_id)}</title></circle>`;
    }
    s += `<text class="muted" x="${px0 - 10}" y="${py + 22}">${fmt(projects)} project branches; their event states branch from the plan's own</text>`;
    const my = 215, merged = P.steps.filter((x) => x.result === "merged");
    const mx0 = 54, mdx = Math.min(80, (W - 140) / Math.max(1, merged.length)); // room for half a name on the left
    s += `<text class="muted" x="${px0 - 10}" y="${my - 16}">${claims.mergesText(P)}</text>`;
    merged.forEach((m, i) => {
      const x = mx0 + i * mdx;
      if (i) s += `<line class="edge" x1="${x - mdx + 7}" y1="${my}" x2="${x - 7}" y2="${my}"/>`;
      s += `<circle class="node merge" cx="${x}" cy="${my}" r="7"><title>+ ${esc(m.project)} · ${esc(m.version_id)}</title></circle>`;
      s += `<text x="${x}" y="${my + (i % 2 ? 34 : 21)}" text-anchor="middle" font-size="9">${esc(m.project)}</text>`;
    });
    s += `</svg>`;
    return s;
  }

  return { render: renderEngine };
}
