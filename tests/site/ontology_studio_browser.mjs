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
  const language = (id) => evaluate(`document.querySelector("#query input[value=${id}]").click()`);
  const update = async (text) => {
    await language("sparql");
    await evaluate(`(() => { const s = document.getElementById("query-example"); s.selectedIndex = [...s.options].findIndex((o) => o.text.startsWith("Update")); s.dispatchEvent(new Event("change")); })()`);
    await fill("query-text", text);
    await click("run-update");
  };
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
  // A missing part leaves no trace, not the word "null".
  const strays = [];
  for (const view of views) {
    await show(view);
    strays.push(...(await evaluate(`[...document.getElementById(${JSON.stringify(view)}).childNodes].filter((n) => n.nodeType !== Node.ELEMENT_NODE).map((n) => "${view}: " + n.textContent)`)));
  }
  check("no view shows stray text", strays.length === 0, strays.join(", "));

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

  // Answers that differ look different, as they are and in full.
  const answer = async (id, text) => {
    await language(id);
    await fill("query-text", text);
    await fill("query-params", "{}");
    await click("run-query");
    const named = await cells("#query");
    await click("query-exact");
    const exact = await cells("#query");
    await click("query-exact");
    return [named, exact].map((rows) => JSON.stringify(rows));
  };
  const literals = await answer("sparql", `SELECT ?value WHERE { VALUES ?value { "test"@en "test"@ja "test" "test"^^<urn:code> "0.50"^^<http://www.w3.org/2001/XMLSchema#decimal> <http://clinic.example/onto#Lung> UNDEF } }`);
  check("literals keep their language and datatype", literals[0] === JSON.stringify([['"test"@en'], ['"test"@ja'], ['"test"'], ['"test"^^<urn:code>'], ['"0.50"^^xsd:decimal'], ["Lung (Clinic)"], ["–"]]), literals[0]);
  check("exact values are RDF terms in full", literals[1] === JSON.stringify([['"test"@en'], ['"test"@ja'], ['"test"'], ['"test"^^<urn:code>'], ['"0.50"^^<http://www.w3.org/2001/XMLSchema#decimal>'], ["<http://clinic.example/onto#Lung>"], ["UNDEF"]]), literals[1]);
  const values = await answer("cypher", `RETURN 0.0001 AS rate, 0.0 AS zero, 9007199254740993 AS big, '"quoted" text' AS quoted, '"no node"@en' AS like, '' AS none, [9007199254740993, 0.25] AS list, null AS missing`);
  check("numbers keep their digits, and text is not taken for a literal", values[0] === JSON.stringify([["0.0001", "0", "9,007,199,254,740,993", '"quoted" text', '"no node"@en', "(no text)", "[9007199254740993, 0.25]", "–"]]), values[0]);
  check("exact values are JSON in full", values[1] === JSON.stringify([["0.0001", "0", "9007199254740993", '"\\"quoted\\" text"', '"\\"no node\\"@en"', '""', "[9007199254740993, 0.25]", "null"]]), values[1]);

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

  // A watched query that fails on new data: the commit is shown, and the failure beside it.

  const place = () => evaluate(`({ viewed: document.getElementById("version").value, head: studio.head("main").version, watch: studio.watch?.version ?? null, commits: studio.order.length })`);
  await language("cypher");
  await fill("query-text", "MATCH (n) WHERE id(n) = 'urn:new' RETURN 1/0 AS value");
  await fill("query-params", "{}");
  await click("watch");
  const before = await place();
  await update("INSERT DATA { <urn:new> <urn:p> <urn:y> . }");
  const after = await place();
  check("the page shows an update that a watched query cannot follow", after.commits === before.commits + 1 && after.viewed === after.head && after.head !== before.head && after.watch === null && (await status()).startsWith(`SPARQL update → version ${after.head} on main`), `${JSON.stringify([before, after])} ${await status()}`);
  check("and says that the watch ended there, and why", (await alert()).includes(`failed on version ${after.head}`) && /division by zero/.test(await alert()) && (await evaluate(`document.getElementById("watch-ended").textContent.includes("division by zero")`)), await alert());
  await update("DELETE DATA { <urn:new> <urn:p> <urn:y> . }");
  check("the next edit goes through", (await place()).commits === after.commits + 1 && (await alert()) === "", await alert());
  // Of several commits in one go, those before a failure stand and are shown.
  await show("curators");
  await evaluate(`studio.m.scenario.alice.push(...["y", "z"].map((o) => ({ message: "a step more", add: [["urn:new", "urn:p", "urn:" + o]] })), { message: "a step that fails", remove: [["urn:no", "urn:p", "urn:no"]] }); location.hash = "#sources"`);
  await show("curators");
  const steps = await place();
  await click("steps-alice");
  const stands = await evaluate(`({ viewed: document.getElementById("version").value, head: studio.head("alice").version, branch: document.getElementById("branch").value, commits: studio.order.length })`);
  check("of several commits, those before a failure stand and are shown", stands.commits === steps.commits + 2 && stands.viewed === stands.head && stands.branch === "alice" && (await alert()) !== "", `${JSON.stringify([steps, stands])} ${await alert()}`);
  await evaluate(`(() => { studio.m.scenario.alice.pop(); const s = document.getElementById("branch"); s.value = "main"; s.dispatchEvent(new Event("change")); })()`);
  // Changing the language or the example lets go of the answer and its index; so does a failed export
  // of the graph that it was to write.
  await show("query");
  const handles = () => evaluate(`JSON.stringify(studio.cg.call("handles"))`);
  await language("cypher");
  const idle = await handles();
  for (let i = 0; i < 2; i++) {
    await language("datalog");
    await click("run-query");
    await click("explain-0");
    check("a Datalog answer explains its facts", (await evaluate(`document.querySelectorAll("#query .why li").length`)) > 1 && (await handles()) !== idle, await alert());
    if (i) await language("cypher");
    else await evaluate(`(() => { const s = document.getElementById("query-example"); s.selectedIndex = 1; s.dispatchEvent(new Event("change")); })()`);
    check(`${i ? "another language" : "another example"} lets go of it`, (await handles()) === idle, await handles());
  }
  await update("INSERT DATA { GRAPH <urn:example> { <urn:s> <urn:p> <urn:o> . } }");
  await show("export");
  const whole = await handles();
  await evaluate(`document.getElementById("export-inferred").checked = true`);
  await click("run-export");
  check("a failed export leaves nothing behind", /named graphs/.test(await alert()) && (await handles()) === whole, `${await alert()} ${await handles()}`);
  await evaluate(`document.getElementById("export-inferred").checked = false`);

  await show("query");
  await update("DELETE DATA { GRAPH <urn:example> { <urn:s> <urn:p> <urn:o> . } }");
  await show("export");
  await click("run-export");
  check("the export carries the provenance", (await evaluate(`document.getElementById("export-text").value.includes('attr:provenance "alice"')`)) === true, await status());
  const figure = (label) => evaluate(`[...document.querySelectorAll("#export .stat")].find((s) => s.textContent.endsWith(${JSON.stringify(label)}))?.firstChild.textContent ?? ""`);
  const figures = {};
  for (const inferred of [false, true]) {
    await evaluate(`document.getElementById("export-inferred").checked = ${inferred}`);
    for (const format of ["turtle", "trig", "ntriples", "nquads"]) {
      await evaluate(`document.getElementById("export-format").value = "${format}"`);
      await click("run-export");
      (figures[inferred] ??= new Set()).add(`${await figure("provenance annotations")} ${await figure("triples marked inferred")}`);
    }
  }
  const expected = await evaluate(`(() => { const { version, reasoner } = studio.record(document.getElementById("version").value); const n = studio.alignmentOf(version).length.toLocaleString("en-US"); return [n + " 0", n + " " + reasoner.inferred.toLocaleString("en-US")]; })()`);
  check("every format shows the same annotations", JSON.stringify([...figures.false, ...figures.true]) === JSON.stringify(expected), JSON.stringify([[...figures.false], [...figures.true], expected]));
  await show("history");
  const rows = await evaluate(`document.querySelectorAll("#history table tbody tr").length`);
  check("the history lists every version", rows === (await evaluate(`window.studio.order.length`)), String(rows));

  for (const view of views) {
    await show(view);
    await t.audit(`accessible names in ${view}`);
  }
  check("the page loaded its data and the Playground's engine", ["/demo/ontology/data/bundle.json", "/playground/chronograph.wasm"].every((p) => t.requests.includes(p)));
});
