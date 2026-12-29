import { emptyMarks, FEATURED, graphsIn, lacksAnother, needsAnother, nodeValues, template, valueName, visualize, visualizeRows } from "./algorithms.js";
import { ChronographError } from "./chronograph.js";
import { $, field, h, jsonInput, setStatus, showError } from "./dom.js";
import { StoppedError } from "./engine.js";
import { fieldText, formatCell, formatNumber, formatPretty, formatValue, largestFirst, truncate } from "./values.js";

const QUERIES = [
  ["Fastest links", "MATCH (a)-[r]-(b) WHERE id(a) < id(b)\nRETURN id(a) AS a, id(b) AS b, weight(r) AS weight\nORDER BY weight, a LIMIT 8", "{}"],
  ["Degree ranking", "MATCH (n)--(m)\nRETURN id(n) AS node, count(m) AS degree\nORDER BY degree DESC, node LIMIT 10", "{}"],
  ["Within two hops", "MATCH (a)-[p*1..2]-(b) WHERE id(a) = $from AND b <> a\nRETURN DISTINCT id(b) AS reachable ORDER BY reachable", '{"from": "Tokyo"}'],
  ["Hubs (by attribute)", "MATCH (n) WHERE n.kind = 'hub'\nRETURN id(n) AS hub ORDER BY hub", "{}"],
  ["Edges by type", "MATCH (a)-[r]->(b) WHERE startNode(r) = a\nRETURN type(r) AS type, count(*) AS edges, sum(weight(r)) AS total\nORDER BY edges DESC", "{}"],
  ["Triangles", "MATCH (a)--(b)--(c)--(a) WHERE id(a) < id(b) AND id(b) < id(c)\nRETURN id(a) AS a, id(b) AS b, id(c) AS c", "{}"],
];

/** The queries and the algorithms, and what the panels say about their answers. */
export function createTools(page) {
  const { S, viewed, content, load, free, edgeCount } = page;
  const waiting = new Set(); // the graphs that the arguments of runs name which have not come yet

  /** What the fields of a tool ask for at the moment. */
  function question(tool) {
    if (tool === "algorithm") return `${$("algorithm").value} ${$("algorithm-args").value.trim() || "{}"}`;
    const params = $("query-params").value.trim();
    return $("query-text").value.trim() + (/^(\{\s*\})?$/.test(params) ? "" : ` with ${params}`);
  }

  /** Takes back all that the last run of a tool has left: the answer or the error, the time, the marks
   * and a graph that the panel offered. Nothing of it may be taken for a part of the next one. */
  function forget(tool) {
    delete S.answers[tool];
    $(`${tool}-result`).replaceChildren();
    showError(`${tool}-error`, null);
    if (S.marks.by === tool) S.marks = emptyMarks(S.marks.version);
    if (tool === "algorithm") {
      $("algorithm-time").textContent = "";
      S.resultDerived = null;
      page.collectDerived();
    }
  }

  /** Shows what a tool has found out about a version, in its panel and on the canvas. */
  function answer(tool, asked, rec, marks, children) {
    S.answers[tool] = { version: rec.version, question: asked };
    S.marks = { ...marks, by: tool };
    $(`${tool}-result`).replaceChildren(...children);
    labelAnswer(tool);
    page.render();
  }

  /** Shows why a tool has no answer. */
  function fail(tool, asked, rec, e) {
    S.answers[tool] = { version: rec.version, question: asked, failed: true };
    showError(`${tool}-error`, e);
    page.render();
  }

  /** Says what the answer of a tool is about if that is not what its fields ask for, or not the version
   * that is viewed. An error about another version is of no use any more. */
  function labelAnswer(tool) {
    const rec = viewed();
    if (S.answers[tool]?.failed && S.answers[tool].version !== rec.version) forget(tool);
    const given = S.answers[tool]?.failed ? undefined : S.answers[tool];
    const elsewhere = given !== undefined && given.version !== rec.version;
    const other = given !== undefined && given.question !== question(tool);
    const panel = $(`${tool}-result`);
    panel.classList.toggle("stale", elsewhere);
    panel.querySelector(":scope > .pg-stale-note")?.remove();
    if (elsewhere || other) {
      panel.prepend(h("p", { class: "pg-stale-note" },
        other ? ["This is the answer to ", h("code", {}, truncate(given.question, 300)), ". "] : [],
        elsewhere ? `Computed on v${given.version}; the canvas shows v${rec.version}, so its marks are hidden.` : []));
    }
    if (tool === "algorithm") $("algorithm-time").hidden = elsewhere || other;
  }

  /** The page has filled in the fields of a tool anew: an error was about what they held before. */
  function askAnew(tool) {
    if (S.answers[tool]?.failed) forget(tool);
    labelAnswer(tool);
  }

  async function runQuery(asked, text, parameters) {
    forget("query");
    const rec = viewed();
    try {
      const params = jsonInput(parameters, "Parameters") ?? {};
      const t0 = performance.now();
      const result = await page.engine.call("query", { snapshot: rec.snapshot, query: text, params, typed: true });
      const ms = performance.now() - t0;
      const shown = result.rows.slice(0, 500);
      answer("query", asked, rec, visualizeRows(result, rec), [
        h("p", { class: "muted small" }, `${result.rows.length} row(s) in ${ms.toFixed(1)} ms${shown.length < result.rows.length ? `; the first ${shown.length} are shown` : ""}`),
        h("table", {}, h("thead", {}, h("tr", {}, result.columns.map((c) => h("th", {}, c)))),
          h("tbody", {}, shown.map((row) => h("tr", {}, row.map((v) => h("td", {}, truncate(formatCell(v), 1000))))))),
      ]);
    } catch (e) {
      if (e instanceof StoppedError) throw e;
      fail("query", asked, rec, e);
      const area = $("query-text");
      if (e instanceof ChronographError && Number.isInteger(e.details.position) && page.attends() && area.value === text) {
        area.focus();
        area.setSelectionRange(e.details.position, Math.min(text.length, e.details.position + 1));
      }
    }
  }

  /** The arguments as the page has filled them in last (`text`), and what for: the `selected` nodes,
   * whether the user has `asked` for these, and the `snapshot` that was viewed. */
  let proposed = { text: null };

  /** Fills in the arguments that the page proposes for the chosen algorithm. They name the selected nodes,
   * unless the viewed version lacks one of them. "Use selection" (`asked`) takes those nodes in any case,
   * and also for arguments that can be left out: the engine says what it cannot find. */
  function proposeArguments(asked) {
    const { name, args, selected } = fillArguments({ selected: S.selected, asked, snapshot: viewed().snapshot });
    askAnew("algorithm");
    page.collectDerived(); // what the field held before may have named one
    if (lacksAnother(name, args)) setStatus(`${name} needs two different nodes, and this graph has only one.`);
    else if (needsAnother(name, selected)) setStatus(`${name} needs two different nodes, so the page proposes the second one.`);
    else if (asked && selected.length === 0) setStatus("No node is selected, so the arguments are what the page proposes.");
    else if (graphsIn(name, args).length) setStatus(`The arguments name the graph that you view now. View another one and run ${name} there to compare the two.`);
  }

  /** Fills in the arguments for these nodes and this snapshot on the viewed version, and returns them with
   * the nodes that were taken. */
  function fillArguments({ selected: wanted, asked, snapshot }) {
    const name = $("algorithm").value;
    const ids = content(viewed()).nodes.map((n) => n.id);
    const selected = asked || wanted.every((id) => ids.includes(id)) ? wanted : [];
    const args = template(name, { ids, selected, snapshot, optional: asked });
    proposed = { selected: wanted, asked, snapshot, text: formatValue(args) };
    $("algorithm-args").value = proposed.text;
    return { name, args, selected };
  }

  /** Makes the same proposal for the version that is viewed now, which can lack the nodes of the last one.
   * What the user has written stays. So does a graph that the arguments name: it is the one to compare
   * this one with. */
  function renewArguments() {
    if ($("algorithm-args").value === proposed.text) fillArguments(proposed);
  }

  /** The graphs that the arguments in the field name. While they cannot be read, that can be any. */
  function argumentGraphs() {
    try {
      return [...waiting].flat().concat(graphsIn($("algorithm").value, jsonInput($("algorithm-args").value, "Arguments")));
    } catch {
      return [...S.derived];
    }
  }

  async function runAlgorithm(asked, name, given) {
    forget("algorithm");
    const rec = viewed();
    try {
      const args = jsonInput(given, "Arguments") ?? {};
      const t0 = performance.now();
      const result = await page.engine.run(rec.snapshot, name, args);
      const time = `${(performance.now() - t0).toFixed(1)} ms`;
      if (result && typeof result === "object" && "digest" in result && "snapshot" in result) {
        try {
          if (result.multigraph) await load(result); // to count its edges
        } catch (e) {
          free([result.snapshot]);
          throw e;
        }
        // The new graph belongs to the panel until its next run (see forget).
        S.derived.add(result.snapshot);
        S.resultDerived = result.snapshot;
        const view = () => {
          if (!S.derived.has(result.snapshot) && !S.byHandle.has(result.snapshot)) {
            return setStatus("That graph was released; run the algorithm again to view it.", true);
          }
          return page.viewDerived(result, name);
        };
        $("algorithm-time").textContent = time;
        answer("algorithm", asked, rec, emptyMarks(rec.version), [
          h("p", {}, `Built a new graph: ${result.nodes} nodes, ${edgeCount(result)}.`),
          h("button", { type: "button", class: "primary", onclick: () => page.act("Showing the new graph", view) }, "View it"),
        ]);
        return;
      }
      const ids = new Set(content(rec).nodes.map((n) => n.id));
      const marks = visualize(name, result, args, { ids, directed: rec.directed, version: rec.version });
      const out = [];
      const values = nodeValues(name, result);
      if (values) {
        const pairs = [...values].sort((p, q) => largestFirst(p[1], q[1])).slice(0, 15);
        out.push(h("table", {}, h("thead", {}, h("tr", {}, h("th", {}, "node"), h("th", {}, valueName(name)))), h("tbody", {}, pairs.map(([id, v]) => h("tr", {}, h("td", {}, fieldText(id)), h("td", {}, formatNumber(v)))))));
      }
      out.push(h("pre", {}, truncate(formatPretty(result), 4000)));
      $("algorithm-time").textContent = time;
      answer("algorithm", asked, rec, marks, out);
      if (marks.layout) page.applyLayout(marks.layout);
    } catch (e) {
      if (e instanceof StoppedError) throw e;
      fail("algorithm", asked, rec, e);
    }
  }

  /** Proposes arguments for another graph, unless the user has written some. */
  function proposeAgain() {
    if ($("algorithm-args").value === proposed.text) proposeArguments(false);
  }

  function setupTools(version) {
    $("query-examples").replaceChildren(...QUERIES.map(([title], i) => h("option", { value: i }, title)));
    const setQuery = (i) => { $("query-text").value = QUERIES[i][1]; $("query-params").value = QUERIES[i][2]; };
    $("query-examples").addEventListener("change", (event) => { setQuery(Number(event.target.value)); askAnew("query"); });
    setQuery(0);
    for (const id of ["query-text", "query-params", "algorithm-args"]) $(id).addEventListener("input", () => labelAnswer(id.split("-")[0]));
    $("algorithm-args").addEventListener("change", page.collectDerived); // the graph that they named may be another one now
    $("run-query").addEventListener("click", () => {
      const asked = [question("query"), $("query-text").value, $("query-params").value];
      page.act("Running the query", () => runQuery(...asked));
    });
    const algorithms = $("algorithm");
    const rest = version.algorithms.filter((a) => !FEATURED.includes(a)).sort();
    algorithms.replaceChildren(
      h("optgroup", { label: "Featured" }, FEATURED.filter((a) => version.algorithms.includes(a)).map((a) => h("option", { value: a }, a))),
      h("optgroup", { label: `All ${version.algorithms.length} algorithms` }, rest.map((a) => h("option", { value: a }, a))),
    );
    algorithms.addEventListener("change", () => proposeArguments(false));
    $("fill-args").addEventListener("click", () => proposeArguments(true));
    $("run-algorithm").addEventListener("click", async () => {
      const name = algorithms.value;
      const asked = [question("algorithm"), name, $("algorithm-args").value];
      const graphs = page.argumentGraphs();
      waiting.add(graphs);
      await page.act(`Running ${name}`, () => runAlgorithm(...asked));
      waiting.delete(graphs);
      page.collectDerived();
    });
  }

  return { proposeArguments, forget, labelAnswer, renewArguments, argumentGraphs, proposeAgain, setupTools };
}
