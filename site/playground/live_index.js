import { emptyMarks } from "./algorithms.js";
import { $, describe, h, setStatus, showError } from "./dom.js";
import { StoppedError } from "./engine.js";
import { edgeKey, fieldText, formatBound, readText } from "./values.js";

/** The live index that follows the commits of a branch. */
export function createLiveIndex(page) {
  const { S, head, content, free } = page;

  function logIndex(label, info) {
    const s = info.stats ?? {};
    const counters = Object.entries(s).filter(([k, v]) => k !== "reason" && v !== 0 && v !== false).map(([k, v]) => `${k}=${v}`).join(" ");
    $("index-log").prepend(h("li", {}, h("span", { class: `mode ${info.mode}` }, info.mode), ` v${info.version} — ${label}`,
      s.reason ? h("div", { class: "stats" }, `reason: ${s.reason}`) : null,
      h("div", { class: "stats" }, counters || "no work counters"),
      info.error_bound !== undefined ? h("div", { class: "stats" }, `L1 error bound ${formatBound(info.error_bound)}`) : null));
  }

  /** What the live index maintains, in words. */
  function indexName({ kind, source }) {
    if (kind === "shortest_paths") return `shortest paths from ${fieldText(source)}`;
    return kind === "components" ? "connected components" : "PageRank";
  }

  function renderIndexState() {
    $("index-state").textContent = S.index ? `Following “${S.index.branch}”: ${indexName(S.index)}, at v${S.index.version}.` : "No index follows this graph.";
  }

  /** The marks of an index, which belong to the version the index is at. */
  async function indexMarks({ index, version, kind, source }) {
    const data = await page.engine.call("index_read", { index });
    const marks = emptyMarks(version);
    if (kind === "shortest_paths") {
      const { directed } = head(); // as all versions of its lineage
      marks.values = new Map(data.distances);
      for (const [child, parent] of data.tree) marks.edges.add(edgeKey(parent, child, directed));
      marks.label = `distance from ${fieldText(source)} (index)`;
    } else if (kind === "components") {
      marks.groups = data.components;
      marks.label = "components (index)";
    } else {
      marks.values = new Map(data.scores);
      marks.label = "PageRank (index)";
    }
    return marks;
  }

  /** Shows the fields of the chosen kind of index only. */
  function showIndexFields() {
    const kind = $("index-kind").value;
    for (const label of document.querySelectorAll("[data-index]")) label.hidden = !label.dataset.index.split(" ").includes(kind);
  }

  /** Builds the chosen index on the branch head. Only a finished one replaces the one before: after
   * a typo in the source that one goes on. */
  async function buildIndex({ kind, policy, typed, selected }) {
    showError("index-error", null);
    const rec = head();
    const fields = { snapshot: rec.snapshot, kind };
    if (kind === "components") fields.weak = rec.directed;
    if (kind !== "pagerank") fields.policy = policy;
    let info;
    let marks;
    let source;
    try {
      // What is left in the field of another kind is not read, whether or not it is an ID.
      if (kind === "shortest_paths") {
        // An empty field names no node, so it stands for the selected or the first one.
        source = typed === "" ? selected ?? content(rec).nodes[0]?.id ?? "" : readText(typed, "Source node");
        fields.source = source;
      }
      info = await page.engine.call("index", fields);
      marks = await indexMarks({ ...info, kind, source });
    } catch (e) {
      if (info) free([], [info.index]);
      if (e instanceof StoppedError) throw e;
      showError("index-error", e, S.index ? `\nThe index from before is still active: ${indexName(S.index)}.` : "");
      return;
    }
    dropIndex();
    S.index = { ...info, kind, source, branch: S.branch, marks };
    S.marks = emptyMarks(); // the index is newer than the last run
    // An empty field stays empty: it stands for the node that is selected when the next index is built.
    if (kind === "shortest_paths" && typed !== "" && $("index-source").value === typed) $("index-source").value = fieldText(source);
    logIndex(`${indexName(S.index)}, built on “${rec.message}”`, info);
    renderIndexState();
    await page.viewVersion(rec.version);
    setStatus(`Index built on the head of “${S.branch}”. Commit, merge or revert on this branch to watch it update.`);
  }

  /** Moves the live index to `rec`, which is about to be the head of the branch. Returns what the status line has to add:
   * an index that cannot follow (its source node was removed, for example) stops. */
  async function advanceIndex(rec) {
    showError("index-error", null); // that was about the head before
    if (!S.index || S.index.branch !== S.branch) return "";
    let info;
    try {
      info = await page.engine.call("index_at", { index: S.index.index, snapshot: rec.snapshot });
      const marks = await indexMarks({ ...S.index, ...info });
      free([], [S.index.index]);
      S.index = { ...S.index, ...info, marks };
      logIndex(rec.message || "(no message)", info);
      return "";
    } catch (e) {
      if (info) free([], [info.index]);
      const stopped = `The live index (${indexName(S.index)}) stopped: ${e.wanted ? "you stopped it" : describe(e)}`;
      showError("index-error", new Error(stopped));
      dropIndex();
      return ` ${stopped}.`;
    } finally {
      renderIndexState();
    }
  }

  /** Ends the live index; what it drew goes with it. */
  function dropIndex() {
    if (S.index) free([], [S.index.index]);
    S.index = null;
    renderIndexState();
  }

  function setupIndex() {
    $("index-kind").addEventListener("change", () => { showIndexFields(); showError("index-error", null); });
    showIndexFields(); // a browser may restore the choice when the page is loaded again
    $("build-index").addEventListener("click", () => {
      const asked = { kind: $("index-kind").value, policy: $("index-policy").value, typed: $("index-source").value, selected: S.selected[0] };
      page.act("Building the index", () => buildIndex(asked));
    });
    $("drop-index").addEventListener("click", () => page.act("Stopping the index", () => {
      dropIndex();
      showError("index-error", null);
      page.render();
      setStatus("Index stopped.");
    }));
  }

  return { renderIndexState, advanceIndex, setupIndex };
}
