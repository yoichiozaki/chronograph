import { ChronographError } from "./chronograph.js";
import { $, describe, field, h, setStatus, showError, svg } from "./dom.js";
import { StoppedError } from "./engine.js";

const LANES = ["var(--lane-0)", "var(--lane-1)", "var(--lane-2)", "var(--lane-3)", "var(--lane-4)", "var(--lane-5)"];

/** The versions and branches: the picture of the history, the time axis, branches, merges, reverts, diffs. */
export function createHistory(page) {
  const { S, head, viewed, remember, prepare, advance, branchAt, touch } = page;

  /** Shows a version that the user has chosen. Of several in quick succession only the last one counts. */
  const choose = (version, undo) => page.act("Showing a version", async () => {
    if (!S.view.derived && version === S.view.version) return;
    if (!S.commits.has(version)) remember(await page.engine.call("ancestor", { snapshot: head().snapshot, version }), { hidden: true });
    await page.viewVersion(version);
  }, { goal: "version", undo });

  function renderBranches() {
    const names = S.branchOrder.filter((b) => S.branches.has(b));
    $("branch").replaceChildren(...names.map((b) => h("option", { value: b, selected: b === S.branch }, b)));
    const others = names.filter((b) => b !== S.branch);
    const merge = $("merge-from");
    const keep = merge.value;
    merge.replaceChildren(...(others.length ? others.map((b) => h("option", { value: b, selected: b === keep }, b)) : [h("option", { value: "" }, "(no other branch)")]));
    $("merge").disabled = !others.length;
    $("scrub-branch").textContent = S.branch;
  }

  function laneOf(rec) {
    const i = S.branchOrder.indexOf(rec.branch);
    return i < 0 ? 0 : i;
  }

  function renderLog() {
    const box = $("graph-log");
    const commits = [...S.commits.values()].filter((c) => !c.hidden).sort((a, b) => b.order - a.order);
    const lanes = Math.max(1, S.branchOrder.length);
    const rowH = 36;
    const x0 = 12;
    const laneW = 14;
    const textX = x0 + lanes * laneW + 6;
    const width = Math.max(180, (box.clientWidth || 240) - 2);
    const chars = Math.max(12, Math.floor((width - textX - 4) / 6.6));
    const clip = (text) => (text.length > chars ? `${text.slice(0, chars - 1)}…` : text);
    // Without a tabindex browsers take the SVG for something to scroll, and stop at it as well.
    const s = svg("svg", { width, height: commits.length * rowH + 8, tabindex: -1, role: "listbox", "aria-label": "Versions, newest first" });
    const row = new Map(commits.map((c, i) => [c.version, i]));
    const cx = (c) => x0 + laneOf(c) * laneW;
    const cy = (c) => row.get(c.version) * rowH + 18;
    const links = svg("g", { "aria-hidden": "true" }, s);
    for (const c of commits) {
      for (const [target, dashed] of [[c.parent, false], [c.mergeOf, true]]) {
        const p = target && S.commits.get(target);
        if (!p || !row.has(p.version)) continue;
        const d = `M${cx(c)},${cy(c)} C${cx(c)},${cy(c) + rowH * 0.6} ${cx(p)},${cy(p) - rowH * 0.6} ${cx(p)},${cy(p)}`;
        svg("path", { d, fill: "none", stroke: LANES[laneOf(dashed ? p : c) % LANES.length], "stroke-width": 2, "stroke-dasharray": dashed ? "4 3" : "" }, links);
      }
    }
    const heads = new Map();
    for (const [b, v] of S.branches) heads.set(v, [...(heads.get(v) ?? []), b]);
    const isViewed = (c) => !S.view.derived && S.view.version === c.version;
    const stop = commits.find(isViewed) ?? commits[0];
    // Drawing anew must not take the focus from the row that has it.
    const focused = box.contains(document.activeElement) ? document.activeElement.dataset.version : undefined;
    for (const c of commits) {
      const g = svg("g", { class: `commit${isViewed(c) ? " viewed" : ""}`, role: "option", "aria-selected": String(isViewed(c)), tabindex: c === stop ? 0 : -1, "data-version": c.version }, s);
      svg("rect", { class: "hit", x: 0, y: cy(c) - rowH / 2, width, height: rowH, fill: "transparent" }, g);
      svg("circle", { cx: cx(c), cy: cy(c), r: 5, fill: LANES[laneOf(c) % LANES.length], stroke: "var(--panel)", "stroke-width": 2 }, g);
      const label = svg("text", { x: textX, y: cy(c) - 2 }, g);
      label.textContent = clip(c.message || "(no message)");
      const names = heads.get(c.version);
      const meta = svg("text", { class: "meta", x: textX, y: cy(c) + 11 }, g);
      // The name of a branch comes first: the rest is also in the title of the version.
      const tag = names ? clip(`⟵ ${names.join(", ")}`) : "";
      const facts = [`v${c.version}`, ...(c.timestamp !== null && c.timestamp !== undefined ? [`t=${c.timestamp}`] : []), `${c.nodes}n ${c.edges}${c.multigraph ? " pairs" : "e"}`];
      while (facts.length > 1 && facts.join(" · ").length + tag.length + 1 > chars) facts.pop();
      meta.textContent = clip(facts.join(" · "));
      if (tag) svg("tspan", { class: "head-label", dx: 6, fill: LANES[laneOf(c) % LANES.length] }, meta).textContent = tag;
      const title = svg("title", {}, g);
      title.textContent = `${c.message}\nversion ${c.version}${c.parent ? `, parent ${c.parent}` : " (root)"}\ndigest ${c.digest.slice(0, 16)}…`;
      g.setAttribute("aria-label", [
        c.message || "(no message)",
        ...(names ?? []).map((name) => `head of ${name}`),
        `version ${c.version}`,
        ...(c.timestamp !== null && c.timestamp !== undefined ? [`time ${c.timestamp}`] : []),
        `${c.nodes} nodes`,
        c.multigraph ? `${c.edges} connected pairs` : `${c.edges} edges`,
      ].join(", "));
      g.addEventListener("click", () => choose(c.version));
    }
    box.replaceChildren(s);
    if (focused !== undefined) focusVersion(focused);
  }

  /** Puts the focus on the row of a version. */
  function focusVersion(version) {
    const row = $("graph-log").querySelector(`[data-version="${version}"]`);
    row?.focus();
    row?.scrollIntoView({ block: "nearest" });
  }

  /** The versions of every branch from the keyboard: the arrow keys, Home and End show the next one.
   * No branch is checked out for it. */
  function setupLog() {
    $("graph-log").addEventListener("keydown", (event) => {
      const rows = [...$("graph-log").querySelectorAll(".commit")];
      const i = rows.indexOf(event.target);
      if (i < 0) return;
      const to = { ArrowDown: i + 1, ArrowUp: i - 1, Home: 0, End: rows.length - 1, Enter: i, " ": i }[event.key];
      if (to === undefined) return;
      event.preventDefault();
      const { version } = rows[Math.max(0, Math.min(rows.length - 1, to))].dataset;
      focusVersion(version);
      choose(version, () => focusVersion(S.view.version));
    });
  }

  let scrubHistory = [];

  function renderScrub() {
    const rec = head();
    if (!rec) return;
    scrubHistory = S.past.get(rec.snapshot);
    const scrub = $("scrub");
    scrub.max = String(scrubHistory.length - 1);
    const at = scrubHistory.findIndex((e) => !S.view.derived && e.version === S.view.version);
    scrub.value = String(at < 0 ? scrubHistory.length - 1 : at);
    scrub.disabled = scrubHistory.length < 2;
    const e = scrubHistory[Number(scrub.value)];
    $("scrub-label").textContent = e ? `${Number(scrub.value) + 1}/${scrubHistory.length}: ${e.message || "(no message)"}${e.timestamp !== null ? ` (t=${e.timestamp})` : ""}` : "";
    scrub.setAttribute("aria-valuetext", $("scrub-label").textContent);
  }

  /** Makes a branch the one that commits go to, and shows its head. */
  async function checkout(name) {
    await page.viewVersion(S.branches.get(name), name);
    showError("index-error", null); // that was about the head of another branch
    renderBranches();
  }

  /** Creates a branch at the viewed graph and checks it out; both the branch form and the banner
   * buttons come here. A derived graph (an operator result) starts a new lineage, so it is first
   * remembered as the branch's root commit. */
  function newBranch() {
    touch();
    const input = field($("form-branch"), "name");
    const typed = input.value;
    return page.act("Creating a branch", () => branchFrom(typed.trim() || `branch-${S.branchOrder.length}`, () => {
      if (input.value === typed) input.value = "";
    }));
  }

  async function branchFrom(name, created) {
    if (S.branches.has(name)) return setStatus(`A branch named “${name}” already exists.`, true);
    await prepare(viewed(), viewed());
    let version = S.view?.version;
    const derived = S.view?.derived;
    if (derived) {
      const known = S.byHandle.get(derived.snapshot);
      if (known) {
        version = known;
      } else {
        const prev = S.branch;
        S.branch = name;
        version = remember(derived, { message: `${S.view.title} (derived)` }).version;
        S.branch = prev;
      }
    }
    if (!S.commits.has(version)) return setStatus("There is no viewed version to branch from.", true);
    branchAt(name, version);
    created();
    await checkout(name);
    setStatus(`Created and checked out branch “${name}”. Commits now go on top of it.${page.misfits()}`);
  }

  async function mergeBranch(other) {
    if (!other || !S.branches.has(other)) return setStatus("Create another branch first.", true);
    const ours = head();
    const theirs = head(other);
    const { note } = await advance(() => page.engine.merge(ours.snapshot, theirs.snapshot, `Merge ${other} into ${S.branch}`), { mergeOf: theirs.version });
    setStatus(`Merged “${other}” into “${S.branch}” (three-way merge).${note}${page.misfits()}`);
  }

  async function revertViewed() {
    if (S.view.derived) return;
    const { note } = await advance(() => page.engine.call("revert", { snapshot: head().snapshot, version: S.view.version, message: `Revert “${S.commits.get(S.view.version).message}”` }));
    setStatus(`Reverted: a new commit applies the inverse of that commit's own changes.${note}${page.misfits()}`);
  }

  async function compareWithHead() {
    if (S.view.derived) return;
    const from = S.view.version;
    const to = S.branches.get(S.branch);
    if (from === to) return setStatus("Select an older version first; the diff goes from it to the head.", true);
    // Compute the comparison before changing the view, so that a failure leaves the view as it was.
    const [old, current] = [S.commits.get(from), S.commits.get(to)];
    let changes;
    let byContent = false;
    try {
      changes = await page.engine.diff(old.snapshot, current.snapshot);
    } catch (e) {
      if (e instanceof StoppedError) throw e;
      if (!(e instanceof ChronographError && e.name === "LineageError")) return setStatus(`Cannot compare: ${describe(e)}`, true);
      // Unrelated lineages (a branch started from a derived graph): compare the contents instead.
      try {
        changes = await page.engine.call("diff_by_content", { old: old.snapshot, new: current.snapshot });
        byContent = true;
      } catch (inner) {
        if (inner instanceof StoppedError) throw inner;
        return setStatus(`These versions belong to unrelated lineages and cannot be compared by content either: ${describe(inner)}`, true);
      }
    }
    S.diffs.set(`${from}->${to}`, changes);
    S.view = { version: to };
    S.compare = from;
    page.refreshView();
    setStatus(byContent
      ? `v${from} and v${to} belong to unrelated lineages, so the diff compares their contents.`
      : `Showing the changes from v${from} to v${to}.`);
  }

  function setupHistory() {
    setupLog();
    $("branch").addEventListener("change", (event) => {
      const name = event.target.value;
      page.act(`Checking out ${name}`, async () => {
        await checkout(name);
        if (page.misfits()) setStatus(page.misfits().trim(), true);
      }, { goal: "branch", undo: renderBranches });
    });
    $("form-branch").addEventListener("submit", (event) => { event.preventDefault(); newBranch(); });
    $("merge").addEventListener("click", () => {
      const other = $("merge-from").value;
      if (other) touch();
      page.act(`Merging ${other}`, () => mergeBranch(other));
    });
    $("revert").addEventListener("click", () => {
      if (!S.view.derived) touch();
      page.act("Reverting", revertViewed);
    });
    $("compare").addEventListener("click", () => page.act("Comparing", compareWithHead));
    $("scrub").addEventListener("input", (event) => {
      const e = scrubHistory[Number(event.target.value)];
      if (e) choose(e.version, renderScrub);
    });
    window.addEventListener("resize", () => renderLog());
  }

  return { renderBranches, renderLog, renderScrub, newBranch, setupHistory };
}
