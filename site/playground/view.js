import { $, h } from "./dom.js";

/** Which version or derived graph the page shows. */
export function createView(page) {
  const { S, head, viewed, isHeadView, edgeCount, load, prepare, free } = page;

  /** Releases the derived graphs (operator results) that nothing leads to any more, and forgets their
   * cached content. One is in use as long as it is viewed, the algorithm panel offers it (until the next
   * run), the arguments there name it, or it is kept as a branch. */
  function collectDerived() {
    const used = [S.view?.derived?.snapshot, S.resultDerived, ...page.argumentGraphs()];
    const live = (h) => used.includes(h) || S.byHandle.has(h);
    const drop = [...S.derived].filter((h) => !live(h));
    if (drop.length) free(drop);
    S.derived = new Set([...S.derived].filter(live));
  }

  /** Shows a version, and makes `branch` the one that commits go to. */
  async function viewVersion(version, branch = S.branch) {
    await prepare(S.commits.get(version), head(branch));
    S.branch = branch;
    for (const snapshot of S.past.keys()) if (snapshot !== head().snapshot) S.past.delete(snapshot);
    const { derived, home } = S.view ?? {};
    // A derived graph keeps its places only if this is the branch that starts from it.
    if (home && S.byHandle.get(derived.snapshot) !== version) Object.assign(S, home);
    S.view = { version };
    S.compare = null;
    collectDerived();
    refreshView();
  }

  /** Shows a derived graph. It has places and a view of its own: `home` is what they were before. */
  async function viewDerived(summary, title) {
    await load(summary);
    const layout = await page.layoutOf(summary);
    page.finishMotion(); // or the nodes would be left on their way
    const { positions, transform } = S;
    S.view = { derived: summary, title, home: S.view.home ?? { positions, transform } };
    S.positions = new Map(positions);
    S.compare = null;
    collectDerived();
    page.place(layout, false);
    refreshView();
  }

  const backToHead = () => page.act("Showing the head", () => viewVersion(S.branches.get(S.branch)));

  function refreshView() {
    const rec = viewed();
    if (!rec) return;
    page.draw();
    renderTitle();
    renderBanner();
    page.renderConflicts();
    page.renderLog();
    page.renderScrub();
    page.renderInspector();
    // The staged edits and the edge form are about the head, which may be another one now.
    page.renderPending();
    page.renewArguments();
    for (const tool of ["query", "algorithm"]) page.labelAnswer(tool);
  }

  function refreshAll() {
    page.renderBranches();
    refreshView();
  }

  function renderTitle() {
    const rec = viewed();
    const t = $("view-title");
    t.replaceChildren(
      S.view.derived ? `Derived: ${S.view.title}` : rec.message || "(no message)",
      " ",
      h("span", { class: "meta" }, `${rec.directed ? "directed" : "undirected"}${rec.multigraph ? " multigraph" : ""} · ${rec.nodes} nodes · ${edgeCount(rec)} · v${rec.version}${rec.timestamp !== null && rec.timestamp !== undefined ? ` · t=${rec.timestamp}` : ""}`),
    );
  }

  function renderBanner() {
    const b = $("banner");
    // Its buttons end what they are about. The title then says where the reader is.
    if (b.contains(document.activeElement)) $("view-title").focus();
    b.replaceChildren();
    b.hidden = true;
    if (S.view.derived) {
      b.hidden = false;
      b.append(
        `Viewing a graph derived by ${S.view.title}; it is a new lineage, not part of the branches.`,
        h("button", { type: "button", onclick: backToHead }, "Back to branch head"),
        h("button", { type: "button", onclick: () => page.newBranch() }, "Start a branch from it"),
      );
    } else if (S.compare) {
      b.hidden = false;
      b.append(`Showing the diff from v${S.compare} to v${S.view.version}: added, removed and changed elements are marked.`,
        h("button", { type: "button", onclick: () => { S.compare = null; refreshView(); } }, "Hide diff"));
    } else if (!isHeadView()) {
      b.hidden = false;
      b.append(
        `Viewing past version v${S.view.version}. New commits go on top of the head of “${S.branch}”.`,
        h("button", { type: "button", onclick: backToHead }, "Back to head"),
        h("button", { type: "button", onclick: () => page.newBranch() }, "Branch from here"),
      );
    }
  }

  return { collectDerived, viewVersion, viewDerived, refreshView, refreshAll };
}
