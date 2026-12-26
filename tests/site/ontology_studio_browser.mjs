// Headless browser check of the Ontology Studio on the built site (see browser.mjs).
//
//   node tests/site/ontology_studio_browser.mjs [site directory, default build/site]
//
// It loads the page, waits for the engine's pipeline, then works through every view with the
// keyboard and the page's own buttons: the repair, the curators' scenario with its merge conflict
// and the semantic conflict, SPARQL, the export and the history. It audits accessible names.

import { browserChecks } from "./browser.mjs";

const page = { name: "studio", site: process.argv[2] ?? "build/site", needs: ["demo/ontology/index.html", "playground/chronograph.wasm"] };
await browserChecks(page, async (t) => {
  const { evaluate, until, key, check } = t;
  const click = async (id) => {
    await evaluate(`document.getElementById(${JSON.stringify(id)}).click()`);
    await until(`document.getElementById("studio").getAttribute("aria-busy") === "false"`, `the action of #${id}`);
  };
  const status = () => evaluate(`document.getElementById("status").textContent`);
  const alert = () => evaluate(`document.getElementById("alert").hidden ? "" : document.getElementById("alert").textContent`);
  const show = async (view) => {
    await evaluate(`location.hash = "#${view}"`);
    await until(`!document.getElementById(${JSON.stringify(view)}).hidden`, `the ${view} view`);
  };
  /** Replaces what a field holds, as somebody who types would. */
  const fill = (id, text) => evaluate(`(() => { const e = document.getElementById(${JSON.stringify(id)}); e.value = ${JSON.stringify(text)}; e.dispatchEvent(new Event("input", { bubbles: true })); })()`);
  const cells = (table) => evaluate(`[...document.querySelectorAll(${JSON.stringify(`${table} tbody tr`)})].map((row) => [...row.children].map((cell) => cell.textContent))`);

  const t0 = Date.now();
  await t.open("demo/ontology/index.html");
  await until(`document.getElementById("studio")?.getAttribute("aria-busy") === "false" && document.getElementById("status").textContent.length > 0`, "the pipeline");
  const ready = Date.now() - t0;
  check("the engine loads and the pipeline runs", (await status()).startsWith("Ready"), `${await status()} ${await alert()}`);
  const timings = await evaluate(`JSON.stringify(window.studio.timings)`);
  t.note(`page ready in ${ready} ms; engine timings: ${timings}`);
  check("the key figures are the engine's", (await evaluate(`[...document.querySelectorAll("#kpis dd")].filter((d) => /\\d/.test(d.textContent)).length`)) === 6);

  // Keyboard: the tabs move with the arrow keys, Home and End, and each panel renders.
  await evaluate(`document.getElementById("tab-sources").focus()`);
  const views = await evaluate(`[...document.querySelectorAll("#views [role=tab]")].map((t) => t.dataset.view)`);
  for (let i = 1; i <= views.length; i++) {
    await key("ArrowRight");
    const view = views[i % views.length];
    const state = await evaluate(`({
      selected: document.querySelector("#views [aria-selected=true]").dataset.view,
      focused: document.activeElement.dataset.view,
      visible: !document.getElementById(${JSON.stringify(view)}).hidden,
      heading: document.querySelector("#${view} h2")?.textContent ?? "",
      roving: [...document.querySelectorAll("#views [role=tab]")].filter((t) => t.tabIndex === 0).length,
    })`);
    check(`ArrowRight reaches ${view}`, state.selected === view && state.focused === view && state.visible && state.heading.length > 0 && state.roving === 1, JSON.stringify(state));
  }
  await key("End");
  check("End selects the last view", (await evaluate(`document.activeElement.dataset.view`)) === views.at(-1));
  await key("Home");
  check("Home selects the first view", (await evaluate(`document.activeElement.dataset.view`)) === views[0]);

  // Parameters keep every digit on their way from the form to the engine.
  await show("query");
  await fill("query-text", "RETURN $x = 9007199254740993 AS same, $deep[0].n = -9223372036854775808 AS low");
  await fill("query-params", '{"x": 9007199254740993, "deep": [{"n": -9223372036854775808}]}');
  await click("run-query");
  check("a query compares a large parameter exactly", JSON.stringify(await cells("#query")) === '[["true","true"]]', `${JSON.stringify(await cells("#query"))} ${await alert()}`);
  await click("watch");
  check("so does a watched query", (await evaluate(`JSON.stringify(studio.cg.call("index_read", { index: studio.watch.index.index }).rows)`)) === "[[true,true]]", await alert());
  await click("unwatch");
  await fill("query-params", "[9007199254740993]");
  await click("run-query");
  check("parameters that are no object are refused", (await alert()).startsWith("the parameters must be a JSON object"), await alert());

  // The workflow through the page's own controls.
  await show("repair");
  await click("compute-repair");
  check("the repair is computed", (await status()).startsWith("Repair computed"), await status());
  await click("apply-repair");
  check("applying the repair commits, and the reasoner follows incrementally", /reasoner incremental/.test(await status()), await status());
  await show("curators");
  for (const who of ["alice", "bob"]) {
    await click(`step-${who}-0`);
    await click(`steps-${who}`);
  }
  check("both curators' scenarios commit", (await evaluate(`document.querySelectorAll("#curators .steps li.done").length`)) > 0 && !(await alert()), await alert());
  await evaluate(`document.getElementById("merge-from").value = "alice"; document.getElementById("merge-into").value = "main"`);
  await click("merge");
  check("alice merges into main", /Merge alice into main/.test(await status()), await status());
  await evaluate(`document.getElementById("merge-from").value = "bob"; document.getElementById("merge-into").value = "main"`);
  await click("merge");
  check("bob's merge reports a conflict", /conflict/.test(await status()) && (await evaluate(`document.querySelectorAll("#curators tbody input[type=radio]").length`)) >= 2, await status());
  await click("resolve");
  check("resolving merges", /Merge bob into main/.test(await status()), await status());
  check("the reasoner shows the semantic conflict of the merge", (await evaluate(`document.querySelector("#curators").textContent.includes("unsatisfiable")`)) === true);
  const undo = await evaluate(`[...document.getElementById("undo-version").options].find((o) => o.textContent.includes("Every pneumonia"))?.value ?? ""`);
  await evaluate(`document.getElementById("undo-version").value = ${JSON.stringify(undo)}`);
  await click("undo");
  check("undoing the axiom restores coherence", /^Undo: /.test(await status()) && (await evaluate(`document.querySelector("#kpis div:nth-child(4) dd").textContent.startsWith("0 ")`)), await status());
  await show("query");
  check("SPARQL is available", (await evaluate(`!document.querySelector("#query input[value=sparql]").disabled`)) === true);
  await evaluate(`document.querySelector("#query input[value=sparql]").click()`);
  await until(`document.getElementById("run-query") !== null`, "the SPARQL view");
  await click("run-query");
  check("a SPARQL query runs on the viewed version", /rows? in/.test(await status()), await status());
  await show("export");
  await click("run-export");
  check("the export carries the provenance", (await evaluate(`document.getElementById("export-text").value.includes('attr:provenance "alice"')`)) === true, await status());
  await show("history");
  const rows = await evaluate(`document.querySelectorAll("#history table tbody tr").length`);
  check("the history lists every version", rows === (await evaluate(`window.studio.order.length`)), String(rows));

  for (const view of views) {
    await show(view);
    await t.audit(`accessible names in ${view}`);
  }
  check("the page loaded its data and the Playground's engine", ["/demo/ontology/data/bundle.json", "/playground/chronograph.wasm"].every((p) => t.requests.includes(p)));
});
