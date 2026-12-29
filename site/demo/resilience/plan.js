import * as claims from "./claims.js";
import { change, esc, exceedance, fmt, laneKey, laneName, pct, siteName, stat } from "./components.js";
import * as T from "./timeline.js";

export function planTab({ D, S, panel, map, playback, player, siteIndex, laneIndex, networks, events }) {
  const { timelineOf, paintGoods } = playback;
  const tab = { render: renderPlan };

  function renderPlan() {
    const P = D.plan;
    const byId = new Map(P.projects.map((p) => [p.id, p]));
    const status = new Map();
    for (const s of P.steps) status.set(s.project, s.result);
    const chosen = new Set(P.portfolio);
    const colors = ["var(--add)", "color-mix(in srgb, var(--add) 70%, var(--accent))", "color-mix(in srgb, var(--add) 45%, var(--accent))", "color-mix(in srgb, var(--add) 25%, var(--accent))", "var(--accent)", "var(--proposed)"];
    const budget = P.portfolio
      .map((id, i) => `<i style="width:${(byId.get(id).cost / Number(P.budget)) * 100}%;background:${colors[i % colors.length]}" title="${esc(byId.get(id).name)}: ¥${byId.get(id).cost}B"></i>`)
      .join("");
    const before = P.risk_before, after = P.risk_after;
    const steps = P.steps
      .map((s) => {
        const p = byId.get(s.project);
        if (s.result === "merged") {
          const top = s.candidates.slice(0, 6);
          const max = Math.max(...top.map((c) => c[2]), 0.001);
          return `<li class="merged" data-built="${s.round}"><span class="chip merged">round ${s.round} · merged</span> <b>${esc(p.name)}</b> (¥${p.cost}B)<br>
            <span class="small">EAL ${fmt(s.eal_before)} → ${fmt(s.eal_after)} pallet-days/year, ${fmt(s.gain_per_billion_yen, 1)} per ¥B · version <code>${esc(s.version_id)}</code></span>
            <div class="small muted">${fmt(s.candidates.length)} candidates merged and evaluated this round (event states moved: ${fmt(s.candidates.reduce((n, c) => n + c[3], 0))}):</div>
            ${top.map((c) => `<div class="cand"><span>${esc(byId.get(c[0]).name)}</span><i class="${c[0] === s.project ? "win" : ""}" style="width:${Math.max(0, c[2] / max) * 100}%"></i><span class="num">${fmt(c[2], 1)}</span></div>`).join("")}</li>`;
        }
        if (s.result === "conflict") {
          const rows = s.conflicts
            .map((c) => `<tr><td>${c.lane[0] === "SRC" ? `production at ${esc(siteName(c.lane[1]))}` : esc(laneName(c.lane[0], c.lane[1]))}</td><td class="num">${c.base == null ? "none" : fmt(c.base)}</td><td class="num">${fmt(c.ours)}</td><td class="num">${fmt(c.theirs)}</td></tr>`)
            .join("");
          return `<li class="conflict"><span class="chip conflict">round ${s.round} · conflict</span> <b>${esc(p.name)}</b> cannot be merged: the plan already changed the same ${s.conflicts.length === 1 ? "value" : "values"} differently.
            <div class="wide"><table><thead><tr><th>Lane</th><th class="num">base</th><th class="num">plan</th><th class="num">project</th></tr></thead><tbody>${rows}</tbody></table></div></li>`;
        }
        return `<li class="over"><span class="chip over">round ${s.round} · over budget</span> <b>${esc(p.name)}</b> needs ¥${p.cost}B, ¥${s.budget_left}B left</li>`;
      })
      .join("");
    const projects = [...P.projects].sort((a, b) => b.gain_per_billion_yen - a.gain_per_billion_yen);
    const label = (id) => (chosen.has(id) ? '<span class="chip merged">chosen</span>' : status.get(id) === "conflict" ? '<span class="chip conflict">conflict</span>' : status.get(id) === "over budget" ? '<span class="chip over">budget</span>' : byId.get(id).gain > 0 ? '<span class="chip">not picked</span>' : '<span class="chip">no gain</span>');
    const A = D.annual, smp = P.sample, X = P.exact, full = X.at(-1);
    const names = (ids) => ids.map((id) => esc(byId.get(id) ? byId.get(id).name : id)).join(" · ");
    const exactRows = X.map((r) => [r, claims.searchResult(r)]).map(([r, { gap, end }]) => `<tr><td class="num">¥${fmt(r.budget)}B</td><td class="num">${fmt(r.greedy.eal)}</td><td class="num">${fmt(r.best.eal)}</td>
        <td class="num">${gap}</td><td class="num">${fmt(r.nodes)}</td><td>${end}</td></tr>`).join("");
    const screen = P.screening;
    panel.innerHTML = `
      <div class="box">
        <h2>Where should ¥${fmt(P.budget)} billion go?</h2>
        <p class="muted small">Each project is a branch of the current network. The planner minimises the expected annual loss (EAL, lost pallet-days per year with the
          illustrative rates of the Annual tab) on a stratified sample of ${claims.sampleText(smp)}
          Every round three-way merges each remaining project into the plan (<code>merge</code>), evaluates the merged version and keeps the best EAL reduction per billion yen.
          Mutually exclusive alternatives change the same lanes, so their merge conflicts. Press play to watch the plan grow round by round.</p>
        <div class="budget" role="img" aria-label="Budget spent">${budget}</div>
        <p class="small">¥${fmt(P.spent)}B of ¥${fmt(P.budget)}B: ${names(P.portfolio)}</p>
        <div class="stats">
          ${stat(`${fmt(P.baseline.eal)} → ${fmt(P.eal_after)}`, "EAL, planning sample", "pallet-days/year")}
          ${stat(`${fmt(A.before.eal)} → ${fmt(A.after.eal)}`, "EAL, independent sample", change(A.before.eal, A.after.eal))}
          ${stat(`${fmt(before.expected_unserved)} → ${fmt(after.expected_unserved)}`, "expected unserved", "per event, on the day")}
          ${stat(`${fmt(P.lost_before)} → ${fmt(P.lost_after)}`, "lost pallet-days", "per event, until repaired")}
          ${stat(`${fmt(before.p99_unserved)} → ${fmt(after.p99_unserved)}`, "99th percentile")}
          ${stat(`${pct(before.share_with_loss, 0)} → ${pct(after.share_with_loss, 0)}`, "events with loss")}
        </div>
        <p class="muted small">Per-event figures over the ${T.plural(before.events, "event")} of the main sample, none of which the planner used; the annual ones on a second stratified sample of ${fmt(A.sample.events)} events.</p>
        ${exceedance([{ name: "current network", values: events.map((e) => e.unserved), cls: "" }, { name: "with the portfolio", values: events.map((e) => e.after), cls: "after" }])}
      </div>
      <div class="box">
        <h3>How good is the greedy portfolio?</h3>
        <p class="muted small">${claims.searchText(X)}</p>
        <div class="wide"><table id="exact"><thead><tr><th class="num">Budget</th><th class="num">Greedy EAL</th><th class="num">Lowest EAL found</th><th class="num">Greedy gap</th><th class="num">Plans evaluated</th><th>Search</th></tr></thead><tbody>${exactRows}</tbody></table></div>
        <p class="small" id="verdict">${claims.verdict(full, names)}</p>
        <p class="small" id="lazy">${claims.lazyText(P, names)}</p>
        <p class="muted small">Screening: a project can only help at a checkpoint where one of its lanes crosses the plan's minimum cut, so ${fmt(screen.screened)} event checkpoints were skipped and ${fmt(screen.evaluated)} evaluated,
          each as a branch of the plan's own state there; ${fmt(screen.checked)} of them were rebuilt from scratch and compared.</p>
      </div>
      <div class="box"><h3>Greedy rounds</h3><ol class="steps">${steps}</ol></div>
      <div class="box">
        <h3>Candidate projects on their own</h3>
        <p class="muted small">Gain = EAL reduction in pallet-days per year${smp.single_strata ? "" : " ± its standard error"}, from the events of the planning sample in which the project helps${claims.isComplete(smp) ? " (rare ones included)" : ""};
          states = event checkpoints at which the project crossed the cut and was evaluated. Hover a row to see the project on the map, or click it to keep it there.</p>
        <div class="wide"><table><thead><tr><th>Project</th><th class="num">¥B</th><th class="num">Gain</th><th class="num">per ¥B</th><th class="num">Events</th><th class="num">States</th><th></th></tr></thead><tbody>
          ${projects.map((p) => `<tr class="clickable${S.project === p.id ? " active" : ""}" data-project="${p.id}" title="${esc(p.note)}"><td><button type="button" class="link" aria-pressed="${S.project === p.id}">${esc(p.name)}</button></td><td class="num">${fmt(p.cost)}</td><td class="num">${fmt(p.gain)}${p.gain_se == null ? "" : ` <span class="muted">± ${fmt(p.gain_se)}</span>`}</td><td class="num">${fmt(p.gain_per_billion_yen, 1)}</td><td class="num">${fmt(p.events_with_gain)}</td><td class="num">${fmt(p.evaluated)}</td><td>${label(p.id)}</td></tr>`).join("")}
        </tbody></table></div>
      </div>`;
    // The round on the clock again, unless a project was chosen: that one stays on the map of the whole plan.
    const rest = () => {
      if (S.tab !== "plan") return; // a row loses the focus with its view, too
      if (S.project && player.scene.index < P.portfolio.length) highlightProject(S.project);
      else tab.paint(player.scene);
    };
    for (const tr of panel.querySelectorAll("tr[data-project]")) {
      for (const type of ["mouseenter", "focusin"]) tr.addEventListener(type, () => highlightProject(tr.dataset.project));
      for (const type of ["mouseleave", "focusout"]) tr.addEventListener(type, rest);
      tr.addEventListener("click", () => {
        S.project = S.project === tr.dataset.project ? null : tr.dataset.project;
        history.replaceState(null, "", S.project ? `#plan/${S.project}` : "#plan");
        for (const r of panel.querySelectorAll("tr[data-project]")) {
          r.classList.toggle("active", r.dataset.project === S.project);
          r.querySelector("button").setAttribute("aria-pressed", String(r.dataset.project === S.project));
        }
        highlightProject(S.project);
      });
    }

    // The network after some rounds: the projects built so far, the newest one marked.
    function paintRound(built) {
      map.reset(networks.rounds[built]);
      const mark = (id, cls) => {
        for (const [u, v] of byId.get(id).lanes) {
          const l = u === "SRC" ? null : laneIndex.get(laneKey(u, v));
          if (l) map.lane(l, cls);
          else map.ring(siteIndex.get(v), `<b>${esc(byId.get(id).name)}</b><br>${esc(byId.get(id).note)}`);
        }
      };
      P.portfolio.slice(0, built).forEach((id, i) => {
        mark(id, "chosen");
        if (i === built - 1) mark(id, "selected");
      });
      map.legend([["var(--goods)", "goods on their way", "dot"], ["var(--add)", "built so far"], ["var(--iso)", "stock or plant project", "◯"]]);
    }
    tab.paint = (scene) => {
      const built = scene.index;
      for (const li of panel.querySelectorAll("li[data-built]")) li.classList.toggle("later", Number(li.dataset.built) > built);
      if (built < P.portfolio.length) paintRound(built);
      else highlightProject(S.project);
      paintGoods(scene.goods);
    };
    function paint() {
      map.reset(networks.plan);
      map.dim(true);
      map.showAbsent(true);
      const rank = { project: 0, conflicting: 1, chosen: 2 };
      const best = new Map();
      for (const p of P.projects) {
        const cls = chosen.has(p.id) ? "chosen" : status.get(p.id) === "conflict" ? "conflicting" : "project";
        for (const [u, v] of p.lanes) {
          if (u === "SRC") {
            map.ring(siteIndex.get(v), `<b>${esc(p.name)}</b><br>${esc(p.note)}`);
            continue;
          }
          const l = laneIndex.get(laneKey(u, v));
          if (l && rank[cls] > (best.has(l) ? rank[best.get(l)] : -1)) best.set(l, cls);
        }
      }
      for (const [l, cls] of best) map.lane(l, cls);
    }
    function highlightProject(id) {
      paint();
      map.legend([
        ["var(--add)", "in the portfolio"],
        ["var(--conflict)", "conflicts with it"],
        ["var(--proposed)", "other candidates"],
        ["var(--iso)", "stock or plant project", "◯"],
      ]);
      const p = byId.get(id);
      if (!p) return;
      for (const [u, v] of p.lanes) {
        const l = u === "SRC" ? null : laneIndex.get(laneKey(u, v));
        if (l) map.lane(l, "selected");
        else map.ring(siteIndex.get(v), esc(p.name));
      }
    }
    const timeline = timelineOf("rounds", () => T.roundTimeline(D));
    player.load(timeline, { clock: timeline.seconds });
  }

  return tab;
}
