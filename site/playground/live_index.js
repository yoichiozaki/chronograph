import { emptyMarks } from "./algorithms.js";
import { $, describe, h, jsonInput, nameIn, resultTable, setStatus, showError } from "./dom.js";
import { StoppedError } from "./engine.js";
import { chooseNodes, indexFound, indexName, indexNodes, markIndex } from "./indexes.js";
import { fieldText, formatBound } from "./values.js";

/** The fields that name nodes, each with what the page calls it. */
const NODE_FIELDS = { source: "Source node", sink: "Sink node", root: "Root node" };
const MOST_ROWS = 500;

/** The live index that follows the commits of a branch. */
export function createLiveIndex(page) {
  const { S, head, content, free } = page;

  function logIndex(label, info) {
    const s = info.stats ?? {};
    const found = indexFound({ ...info, kind: S.index.kind });
    const counters = Object.entries(s).filter(([k, v]) => k !== "reason" && v !== 0 && v !== false).map(([k, v]) => `${k}=${v}`).join(" ");
    $("index-log").prepend(h("li", {}, h("span", { class: `mode ${info.mode}` }, info.mode), ` v${info.version} — ${label}`,
      s.reason ? h("div", { class: "stats" }, `reason: ${s.reason}`) : null,
      h("div", { class: "stats" }, counters || "no work counters"),
      found ? h("div", { class: "stats" }, found) : null,
      info.error_bound !== undefined ? h("div", { class: "stats" }, `L1 error bound ${formatBound(info.error_bound)}`) : null));
  }

  function renderIndexState() {
    $("index-state").textContent = S.index ? `Following “${S.index.branch}”: ${indexName(S.index)}, at v${S.index.version}.` : "No index follows this graph.";
    const { rows, columns } = S.index?.table ?? {};
    $("index-result").replaceChildren(...(rows ? [
      h("p", { class: "muted small" }, `${rows.length} row(s) at v${S.index.version}${rows.length > MOST_ROWS ? `; the first ${MOST_ROWS} are shown` : ""}`),
      resultTable(columns, rows.slice(0, MOST_ROWS)),
    ] : []));
  }

  /** What an index has at its version: the marks, and for a query the table. */
  async function readIndex(index) {
    const data = await page.engine.call("index_read", { index: index.index });
    return { marks: markIndex(data, index, head().directed), table: index.kind === "standing_query" ? data : null };
  }

  /** Shows the fields of the chosen kind of index only. */
  function showIndexFields() {
    const kind = $("index-kind").value;
    for (const label of document.querySelectorAll("[data-index]")) label.hidden = !label.dataset.index.split(" ").includes(kind);
  }

  /** What the engine is asked for: the fields of this kind only. What is left in the field of another kind is
   * not read, whether or not it is an ID. */
  function indexRequest({ kind, policy, nodes, query, params, selected }, rec) {
    const request = { snapshot: rec.snapshot, kind };
    if (kind === "components") request.weak = rec.directed;
    if (kind !== "pagerank") request.policy = policy;
    if (kind === "standing_query") Object.assign(request, { query, params: jsonInput(params, "Parameters") });
    // An empty field names no node.
    const typed = indexNodes(kind).map((name) => [name, nodes[name] === "" ? undefined : nameIn(nodes[name], NODE_FIELDS[name])]);
    return Object.assign(request, chooseNodes(kind, Object.fromEntries(typed), { ids: content(rec).nodes.map((n) => n.id), selected }));
  }

  /** Builds the chosen index on the branch head. Only a finished one replaces the one before: after
   * a typo in the source that one goes on. */
  async function buildIndex(asked) {
    showError("index-error", null);
    const rec = head();
    const { kind, nodes } = asked;
    let info;
    let built;
    try {
      const request = indexRequest(asked, rec);
      info = await page.engine.call("index", request);
      built = { ...request, ...info, kind };
      // They depend on the text and the parameters only, so one answer tells them for all versions.
      if (kind === "standing_query") built.kinds = (await page.engine.call("query", { snapshot: rec.snapshot, query: request.query, params: request.params, typed: true })).kinds;
      Object.assign(built, await readIndex(built));
    } catch (e) {
      if (info) free([], [info.index]);
      if (e instanceof StoppedError) throw e;
      showError("index-error", e, S.index ? `\nThe index from before is still active: ${indexName(S.index)}.` : "");
      return;
    }
    dropIndex();
    S.index = { ...built, branch: S.branch };
    S.marks = emptyMarks(); // the index is newer than the last run
    // An empty field stays empty: it stands for the node that is selected when the next index is built.
    for (const name of indexNodes(kind)) {
      const input = $(`index-${name}`);
      if (nodes[name] !== "" && input.value === nodes[name]) input.value = fieldText(built[name]);
    }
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
      const read = await readIndex({ ...S.index, ...info });
      free([], [S.index.index]);
      S.index = { ...S.index, ...info, ...read };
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
      const nodes = Object.fromEntries(Object.keys(NODE_FIELDS).map((name) => [name, $(`index-${name}`).value]));
      const asked = { kind: $("index-kind").value, policy: $("index-policy").value, nodes, query: $("index-query").value, params: $("index-params").value, selected: S.selected };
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
