// Headless browser check of the Ontology Studio on the built site (see browser.mjs).
//
//   node tests/site/ontology_studio_browser.mjs [site directory, default build/site]
//
// It loads the page, waits for the engine's pipeline, then works through every view with the
// keyboard and the page's own buttons: the repair, the curators' scenario with its merge conflict
// and the semantic conflict, SPARQL, the export and the history. It audits accessible names.

import { browserChecks } from "./browser.mjs";
import { OVERFLOW } from "./overflow.mjs";

const page = { name: "studio", site: process.argv[2] ?? "build/site", needs: ["demo/ontology/index.html", "playground/chronograph.wasm"] };
await browserChecks(page, async (t) => {
  const { evaluate, until, check } = t;
  const key = async (name) => {
    await t.key(name);
    await until(`document.getElementById("studio").getAttribute("aria-busy") === "false"`, `the action of ${name}`);
  };
  /** Controls that lost the focus: a control that is still there must have it after its action, and if
   * it is gone, something else must. */
  const lost = [];
  const click = async (id) => {
    await evaluate(`(() => { const e = document.getElementById(${JSON.stringify(id)}); e.focus(); e.click(); })()`);
    await until(`document.getElementById("studio").getAttribute("aria-busy") === "false"`, `the action of #${id}`);
    const at = await evaluate(`(() => { const e = document.getElementById(${JSON.stringify(id)}), at = document.activeElement; return (e && !e.disabled ? at === e : at !== document.body) || (at.id || at.tagName); })()`);
    if (at !== true) lost.push(`${id} (${at})`);
  };
  /** The control that has the focus: its ID, or its element and text. */
  const focus = () => evaluate(`(() => { const e = document.activeElement; return e.id || e.tagName + " " + e.textContent.slice(0, 30); })()`);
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
  /** What is wider than the screen of a phone, collected from the views as they are worked through. */
  const wide = [];
  const narrow = async (what) => {
    for (const width of [320, 360, 390]) {
      await t.emulate({ size: [width, 740] });
      const { page, out } = await evaluate(OVERFLOW);
      if (page > 0 || out.length) wide.push(`${what} at ${width}: ${page} pixels, ${out.join(", ")}`);
    }
    await t.emulate({});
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

  // The focus stays with a control that is drawn anew, or goes to what takes its place.
  const on = (id) => evaluate(`document.getElementById(${JSON.stringify(id)}).focus()`);
  const choose = (id, value) => evaluate(`(() => { const e = document.getElementById("${id}"); e.focus(); e.value = "${value}"; e.dispatchEvent(new Event("change", { bubbles: true })); })()`);
  await show("query");
  await on("language-cypher");
  const languages = [];
  for (let i = 0; i < 3; i++) {
    await key("ArrowRight");
    languages.push(await evaluate(`[document.activeElement.value, document.querySelector("#query [name=backend]:checked").value]`));
  }
  check("the arrow keys walk through the languages", JSON.stringify(languages) === '[["datalog","datalog"],["sparql","sparql"],["cypher","cypher"]]', JSON.stringify(languages));
  await choose("query-example", "2");
  check("an example keeps the focus on the list", (await focus()) === "query-example", await focus());
  await show("alignment");
  await on("align-text");
  await t.text("lun");
  await key("ArrowLeft");
  await key("ArrowLeft");
  await t.text("ung l");
  const typed = await evaluate(`({ text: document.getElementById("align-text").value, caret: document.getElementById("align-text").selectionStart, rows: document.querySelectorAll("#alignment .scroll tbody tr").length, count: document.querySelector("#alignment [role=status]").textContent })`);
  check("typing in a search field moves neither focus nor caret", (await focus()) === "align-text" && typed.text === "lung lun" && typed.caret === 6 && typed.rows === 0 && typed.count.startsWith("0 of"), JSON.stringify(typed));
  await fill("align-text", "");
  const pairs = `[...document.querySelectorAll("#alignment [data-list=pairs]")]`;
  const at = () => evaluate(`({ place: ${pairs}.indexOf(document.activeElement), label: document.activeElement.getAttribute("aria-label"), id: document.activeElement.id, scrolled: document.querySelector("#alignment .scroll").scrollTop })`);
  await evaluate(`${pairs}[120].focus()`);
  const row = await at();
  await key(" ");
  const rejected = await at();
  check("rejecting a correspondence leaves the focus on its row", row.label.startsWith("Reject") && rejected.label.startsWith("Accept") && rejected.id === row.id && rejected.place === 120 && rejected.scrolled === row.scrolled, JSON.stringify([row, rejected]));
  await key(" ");
  await choose("align-filter", "held");
  await evaluate(`${pairs}[120].focus()`);
  const [held, below] = [await at(), await evaluate(`${pairs}[121].id`)];
  await key(" ");
  const next = await at();
  check("when the row goes, the next one takes its place", next.id === below && next.place === 120 && next.id !== held.id && next.scrolled === held.scrolled, JSON.stringify([held, next, below]));
  await choose("align-filter", "all");
  await click(held.id);
  for (const [view, ids] of [["alignment", ["run-align"]], ["reasoning", ["check-reasoner"]], ["validation", ["write-report"]], ["history", ["view-version-1:0", "diff"]]]) {
    await show(view);
    for (const id of ids) await click(id);
  }
  await choose("branch", "main");
  check("the choice of a branch keeps the focus", (await focus()) === "branch", await focus());
  await show("validation");
  await choose("val-severity", "Warning");
  check("so does a filter of the report", (await focus()) === "val-severity" && (await evaluate(`document.querySelectorAll("#validation .scroll tbody tr").length`)) === 7, await focus());
  await choose("val-severity", "all");
  // The shapes of the studio have no sh:Info, so a result on display gets it.
  await evaluate(`studio.validation(studio.order.at(-1)).results.find((r) => r.severity.endsWith("#Violation")).severity = "http://www.w3.org/ns/shacl#Info"`);
  await choose("version", await evaluate(`studio.order.at(-1)`));
  await choose("val-severity", "Info");
  const info = await evaluate(`[...document.querySelectorAll("#validation .scroll tbody .chip")].map((e) => [e.textContent, e.className])`);
  check("a result that only informs is not marked like a violation, and can be selected", JSON.stringify(info) === '[["info","chip info"]]', JSON.stringify(info));
  await evaluate(`studio.validation(studio.order.at(-1)).results.find((r) => r.severity.endsWith("#Info")).severity = "http://www.w3.org/ns/shacl#Violation"`);
  await choose("val-severity", "all");

  // Parameters keep every digit on their way from the form to the engine.
  await show("query");
  await fill("query-text", "RETURN $x = 9007199254740993 AS same, $deep[0].n = -9223372036854775808 AS low");
  await fill("query-params", '{"x": 9007199254740993, "deep": [{"n": -9223372036854775808}]}');
  await click("run-query");
  check("a query compares a large parameter exactly", JSON.stringify(await cells("#query")) === '[["true","true"]]', `${JSON.stringify(await cells("#query"))} ${await alert()}`);
  await click("watch");
  check("a watched query of one row has one row", (await status()).startsWith("Watching 1 row on main: "), await status());
  check("so does a watched query", (await evaluate(`studio.watched().then(r => JSON.stringify(r.rows))`)) === "[[true,true]]", await alert());
  await click("stop-watch");
  await fill("query-params", "[9007199254740993]");
  await click("run-query");
  check("parameters that are no object are refused", (await alert()).startsWith("the parameters must be a JSON object"), await alert());

  // A SPARQL text is run or committed as what it is, whichever example was chosen before.
  await language("sparql");
  const commits = await evaluate(`studio.order.length`);
  await fill("query-text", `INSERT DATA { <http://clinic.example/onto#Lung> <urn:note> ?note }`);
  await click("run-update");
  check("a variable without a value is refused in INSERT DATA", (await alert()).includes("variables are not allowed") && (await evaluate(`studio.order.length`)) === commits, await alert());
  await fill("query-params", '{"note": "\\"ok\\""}');
  await click("run-update");
  check("an update can be written in the place of a query", (await alert()) === "" && (await status()).includes("1 operation, 0 quads deleted, 1 inserted"), `${await status()} ${await alert()}`);
  await choose("query-example", "3");
  await fill("query-text", `SELECT ?note { <http://clinic.example/onto#Lung> <urn:note> ?note }`);
  await click("run-query");
  check("and a query in the place of an update", JSON.stringify(await cells("#query")) === '[["\\"ok\\""]]', `${JSON.stringify(await cells("#query"))} ${await alert()}`);
  await fill("query-text", `DELETE DATA { <http://clinic.example/onto#Lung> <urn:note> "ok" }`);
  await click("run-update");
  await fill("query-text", "SELECT ?x { VALUES ?x { 9007199254740993 1.0E0 true } FILTER(sameTerm(?x, $i) || sameTerm(?x, $f) || sameTerm(?x, $b)) }");
  await fill("query-params", '{"i": 9007199254740993, "f": 1.0, "b": true}');
  await click("run-query");
  check("numbers and booleans are parameters of SPARQL", (await cells("#query")).length === 3 && (await alert()) === "", `${JSON.stringify(await cells("#query"))} ${await alert()}`);
  await language("cypher");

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
  const names = await answer("sparql", `SELECT ?constructor ?toString ?__proto__ WHERE { VALUES (?constructor ?toString ?__proto__) { (UNDEF "a" UNDEF) ("b" UNDEF <urn:c>) } }`);
  check("a variable that is not bound is empty, whatever its name", JSON.stringify(names) === JSON.stringify(['[["–","\\"a\\"","–"],["\\"b\\"","–","<urn:c>"]]', '[["UNDEF","\\"a\\"","UNDEF"],["\\"b\\"","UNDEF","<urn:c>"]]']), `${names} ${await alert()}`);
  const values = await answer("cypher", `RETURN 0.0001 AS rate, 0.0 AS zero, 9007199254740993 AS big, '"quoted" text' AS quoted, '"no node"@en' AS like, '' AS none, [9007199254740993, 0.25] AS list, null AS missing`);
  check("numbers keep their digits, and text is not taken for a literal", values[0] === JSON.stringify([["0.0001", "0.0", "9,007,199,254,740,993", '"quoted" text', '"no node"@en', "(no text)", "[9007199254740993, 0.25]", "–"]]), values[0]);
  check("exact values are JSON in full", values[1] === JSON.stringify([["0.0001", "0.0", "9007199254740993", '"\\"quoted\\" text"', '"\\"no node\\"@en"', '""', "[9007199254740993, 0.25]", "null"]]), values[1]);
  const numbers = await answer("cypher", "RETURN 1 AS a, 1.0 AS b, -0.0 AS c, [1, 1.0, {x: 2.0}] AS d");
  check("a float is not taken for an integer", numbers.every((rows) => rows === JSON.stringify([["1", "1.0", "-0.0", '[1, 1.0, {"x": 2.0}]']])), numbers.join(" "));

  const texts = ['"\\Uffffffff"', '"\\uZZZZ"@en'];
  const almost = await answer("cypher", `RETURN ${texts.map((text) => JSON.stringify(text)).join(" AS a, ")} AS b`);
  check("a text that only begins like a literal is shown as it is", JSON.stringify(almost) === JSON.stringify([JSON.stringify([texts]), JSON.stringify([texts.map((text) => JSON.stringify(text))])]) && (await alert()) === "", `${almost} ${await alert()}`);

  /** The statements about the axiom of a row that its columns do not show: how many it says there are, and what is
   * there on demand, headings and annotations. */
  const further = (view) => evaluate(`[...document.querySelectorAll("#${view} .more")].map((e) => [e.querySelector("summary").textContent, e.open, ...[...e.querySelectorAll("div.muted, ul")].map((x) => (x.matches("ul") ? [...x.children].map((li) => li.innerText.replace(/\\s+/g, " ").trim()).sort() : x.innerText))])`);
  const about = (axiom) => `?r <http://www.w3.org/1999/02/22-rdf-syntax-ns#reifies> <<( ${axiom} )>>`;
  const tb = "<http://clinic.example/onto#Tuberculosis> <http://www.w3.org/2002/07/owl#equivalentClass> <http://registry.example/rd/R11914>";

  // The workflow through the page's own controls.
  await show("query");
  await update(`INSERT { ?r <http://www.w3.org/2000/01/rdf-schema#comment> "Keep it" } WHERE { ${about(tb)} }`);
  await show("repair");
  await click("compute-repair");
  check("the repair is computed", (await status()).startsWith("Repair computed"), await status());
  await evaluate(`document.querySelectorAll("#repair details").forEach((d) => { d.open = true; })`);
  await until(`document.querySelector("#repair .more ul")`, "what else is said about a correspondence");
  await narrow("the repair with its derivations");
  const taken = await further("repair");
  check("a repair shows what else it removes", JSON.stringify(taken) === JSON.stringify([["1 more statement about Tuberculosis = TB", true, "Removing the axiom also removes:", ['rdfs:comment "Keep it"; confidence 0.9; matcher "synonym"; provenance "aligner"']]]), JSON.stringify(taken));
  // It is the repair of that version, wherever the branch goes and whatever is on display.
  const applicable = () => evaluate(`!document.getElementById("apply-repair").disabled`);
  const computed = await evaluate(`document.getElementById("version").value`);
  const appliable = [await applicable()];
  await show("query");
  await update("INSERT DATA { <urn:elsewhere> <urn:p> <urn:q> }");
  await language("cypher");
  await show("repair");
  appliable.push(await applicable());
  await choose("version", computed);
  appliable.push(await applicable());
  await choose("version", await evaluate(`studio.head("main").version`));
  await click("compute-repair");
  appliable.push(await applicable());
  check("a repair is committed on the version that it was computed for only", appliable.join() === "true,false,false,true", appliable.join());
  await click("apply-repair");
  check("applying the repair commits, and the reasoner follows incrementally", /reasoner incremental/.test(await status()), await status());
  check("when the last control of a task is done with, the heading has the focus", (await focus()) === "H2 Repair", await focus());
  await show("curators");
  for (const who of ["alice", "bob"]) {
    await click(`step-${who}-0`);
    check(`after a step of ${who}, the next one has the focus`, (await focus()) === `step-${who}-1`, await focus());
    await click(`steps-${who}`);
  }
  check("both curators' scenarios commit", (await evaluate(`document.querySelectorAll("#curators .steps li.done").length`)) > 0 && !(await alert()), await alert());
  await evaluate(`document.getElementById("merge-from").value = "alice"; document.getElementById("merge-into").value = "main"`);
  await click("merge");
  check("alice merges into main", /Merge alice into main/.test(await status()), await status());
  await evaluate(`document.getElementById("merge-from").value = "bob"; document.getElementById("merge-into").value = "main"`);
  await click("merge");
  check("bob's merge reports a conflict", /conflict/.test(await status()) && (await evaluate(`document.querySelectorAll("#curators tbody input[type=radio]").length`)) >= 2, await status());
  await narrow("a merge conflict");
  // The conflict is one between the two versions that were merged. When a branch moves on, there is nothing
  // to resolve before the merge has run again and shows what the new versions say.
  const conflict = () => evaluate(`({
    buttons: [...document.querySelectorAll("#merge-again, #resolve")].map((e) => e.id).join(),
    moved: document.getElementById("merge-moved")?.textContent ?? "",
    sides: [...document.querySelectorAll("#curators tbody tr td:nth-child(-n+4)")].slice(2, 4).map((e) => e.textContent),
    kept: document.querySelector("#curators tbody input:checked")?.value,
    commits: studio.order.length,
  })`);
  const seen = [];
  for (const [branch, text] of [["bob", `INSERT { ?r <https://yoichiozaki.github.io/chronograph/attr#note> "signed off" } WHERE { ?r <https://yoichiozaki.github.io/chronograph/attr#provenance> "bob" ; <https://yoichiozaki.github.io/chronograph/attr#confidence> ?c FILTER(?c < 1) }`], ["main", "INSERT DATA { <urn:elsewhere> <urn:p> <urn:o> }"]]) {
    await show("query");
    await choose("branch", branch);
    await update(text);
    await language("cypher");
    await show("curators");
    const stale = await conflict();
    await click("merge-again");
    seen.push([stale, await conflict()]);
    await evaluate(`document.getElementById("keep-0-theirs").click()`);
  }
  const [[one, other], [two, last]] = seen;
  check("a conflict cannot be resolved after a branch has moved on", one.buttons === "merge-again" && /bob has moved on to \d+:\d+ \(SPARQL update\)/.test(one.moved) && two.buttons === "merge-again" && /main has moved on to/.test(two.moved), JSON.stringify([one, two]));
  check("the merge runs again and shows what was written since", other.buttons === "resolve" && other.commits === one.commits && other.sides[1].includes('note "signed off"') && !other.sides[0].includes("note") && last.commits === two.commits && !(await alert()), JSON.stringify([other, last]));
  check("a choice stays with a conflict that is the same", other.kept === "ours" && last.kept === "theirs" && JSON.stringify(last.sides) === JSON.stringify(other.sides), JSON.stringify([other, last]));
  await evaluate(`document.getElementById("keep-0-ours").click()`);
  await click("resolve");
  check("resolving merges", /Merge bob into main/.test(await status()), await status());
  const outcome = () => evaluate(`document.getElementById("merge-result").textContent`);
  check("the reasoner shows the semantic conflict of the merge, which neither side had", /the merged ontology has 2 unsatisfiable classes, and both main \(\d+:\d+\) and bob \(\d+:\d+\) were coherent:/.test(await outcome()) && !(await outcome()).includes("before this merge"), await outcome());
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

  // A watched query goes on whatever text it finds.
  await language("cypher");
  await fill("query-text", "MATCH (n) WHERE id(n) = 'urn:new' RETURN $text AS text");
  await fill("query-params", JSON.stringify({ text: texts[0] }));
  await click("watch");
  await update("INSERT DATA { <urn:new> <urn:p> <urn:y> . }");
  await update("DELETE DATA { <urn:new> <urn:p> <urn:y> . }");
  const feed = (await cells("#query .wide")).map((row) => row.slice(2, 5));
  check("a text that only begins like a literal ends no watch", JSON.stringify(feed) === JSON.stringify([["incremental", texts[0], "–"], ["incremental", "–", texts[0]]]) && (await alert()) === "", `${JSON.stringify(feed)} ${await alert()}`);
  await language("cypher");
  await click("stop-watch");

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

  // What the annotations of a correspondence say can be any term, and every view takes it.
  const clinic = "http://clinic.example/onto#", registry = "http://registry.example/rd/", attr = "https://yoichiozaki.github.io/chronograph/attr#";
  const size = () => evaluate(`document.querySelector("#kpis div:nth-child(3) dd").firstChild.textContent`);
  const search = async (text) => {
    await show("alignment");
    await fill("align-text", text);
    return cells("#alignment .scroll");
  };
  const correspondences = parseInt(await size(), 10);
  await show("query");
  await update(`PREFIX attr: <${attr}> INSERT DATA { <${clinic}New> <http://www.w3.org/2002/07/owl#equivalentClass> <${registry}New> {| attr:matcher "manual"@en ; attr:confidence "high" ; attr:provenance <urn:person:dora>, "erin" |} }`);
  check("a correspondence counts whatever its annotations say", (await size()) === `${correspondences + 1} correspondences` && (await alert()) === "", `${correspondences} ${await size()} ${await alert()}`);
  const drawn = [];
  for (const view of views) {
    await show(view);
    drawn.push(await evaluate(`document.querySelector("#${view} h2")?.nextElementSibling?.textContent.startsWith("This cannot be shown") === false`));
  }
  check("every view shows the version", drawn.every(Boolean), drawn.join());
  const [annotated, ...more] = await search(`${clinic}New`);
  check("a row shows the terms as they are", JSON.stringify([annotated, more]) === JSON.stringify([["clinic:New (Clinic)", "rd:New (Registry)", "class", '"high"', '"manual"@en', "no", "erin, <urn:person:dora>", "Reject"], []]), JSON.stringify([annotated, more]));
  await show("repair");
  await click("compute-repair");
  check("the repair says which correspondences it takes for certain", (await evaluate(`document.getElementById("repair").textContent.includes("1 correspondence of this version has no confidence from 0 to 1")`)) && (await alert()) === "", await alert());
  await show("export");
  await click("run-export");
  check("the export has them, too", await evaluate(`['attr:matcher "manual"@en', 'attr:confidence "high"', "<urn:person:dora>", '"erin"'].every((said) => document.getElementById("export-text").value.includes(said))`), await alert());
  await search(`${clinic}New`);
  await evaluate(`document.querySelector("#alignment [data-list=pairs]").focus()`);
  await key(" ");
  check("rejecting it takes it away with all of that", (await size()) === `${correspondences} correspondences` && (await search(`${clinic}New`)).length === 0 && (await evaluate(`studio.query("sparql", studio.head("main").version, "SELECT ?s { { ?s ?p <urn:person:dora> } UNION { ?s ?p '''manual'''@en } }").then(r => r.rows.length)`)) === 0, `${await size()} ${await alert()}`);
  await show("export");
  await click("run-export");
  check("and the version can be exported", / characters in /.test(await status()) && (await alert()) === "", await alert());

  // A row says how much more is said about its axiom than it shows. Whoever wants to know sees all of it, with the
  // keyboard, too, before a rejection takes it away.
  const digest = () => evaluate(`studio.head("main").digest`);
  const plain = await digest();
  await show("query");
  await update(`PREFIX attr: <${attr}> INSERT { ?r <http://www.w3.org/2000/01/rdf-schema#comment> "Seen twice"@en } WHERE { ${about(tb)} } ;
    INSERT DATA { ${tb} {| attr:reviewer <urn:person:dora> ; attr:confidence 0.5 |} . <urn:claim> <http://www.w3.org/1999/02/22-rdf-syntax-ns#reifies> <<( ${tb} )>> ; attr:note "cited" }`);
  await search("");
  const unfolded = [await further("alignment")];
  await search(`${clinic}Tuberculosis`);
  await on("align-text");
  await key("Tab");
  await key("Enter");
  await until(`document.querySelector("#alignment .more ul")`, "what else is said about a correspondence");
  unfolded.push(await further("alignment"));
  const walk = [await focus()];
  await narrow("a row with all that is said about its axiom");
  await t.emulate({ size: [320, 740] });
  const room = await evaluate(`(() => { const e = document.querySelector("#alignment .more"), frame = e.closest(".scroll"); return [e.offsetWidth, e.scrollWidth, frame.clientWidth]; })()`);
  await t.emulate({});
  check("a row says how much more is said about its axiom", JSON.stringify(unfolded[0]) === JSON.stringify([["4 more statements about Tuberculosis = TB", false]]), JSON.stringify(unfolded[0]));
  const others = ["What others say stays:", ['note "cited"']];
  check("and shows it on demand", JSON.stringify(unfolded[1]) === JSON.stringify([["4 more statements about Tuberculosis = TB", true, "Removing the axiom also removes:", ['confidence "0.5"^^xsd:decimal; reviewer <urn:person:dora>', 'rdfs:comment "Seen twice"@en; confidence 1.0; matcher "curator"; provenance "alice"'], ...others]]), JSON.stringify(unfolded[1]));
  check("which fits on a phone", room[0] <= room[2] && room[1] <= room[0], room.join());
  await key("Tab");
  walk.push(await focus(), await evaluate(`document.getElementById(document.activeElement.getAttribute("aria-describedby")).textContent`));
  await key(" ");
  walk.push(await focus());
  await until(`document.querySelector("#alignment .more ul")`, "annotations after rejecting");
  const left = await further("alignment");
  const [name] = walk[0].split("more-alignment-").slice(1);
  check("the keyboard gets there, and from there to the decision", JSON.stringify(walk) === JSON.stringify([`more-alignment-${name}`, `pair-${name}`, unfolded[0][0][0], `pair-${name}`]) && name.startsWith("class-clinic:Tuberculosis="), JSON.stringify(walk));
  check("after a rejection, the row has what others say", JSON.stringify(left) === JSON.stringify([["1 more statement about Tuberculosis = TB", true, "Others say:", others[1]]]) && (await size()) === `${correspondences - 1} correspondences`, JSON.stringify(left));
  await show("curators");
  await click("undo");
  await show("alignment");
  await until(`document.querySelector("#alignment .more ul")`, "annotations after the undo");
  const again = await further("alignment");
  check("an undo brings all of it back, and the row is still open", JSON.stringify(again) === JSON.stringify(unfolded[1]) && (await alert()) === "", `${JSON.stringify(again)} ${await alert()}`);
  await show("curators");
  await choose("undo-version", await evaluate(`studio.order.at(-3)`));
  await click("undo");
  await show("alignment");
  check("a row says nothing if it shows everything", (await digest()) === plain && (await further("alignment")).length === 0, `${await status()} ${await alert()}`);

  // A pair of one IRI each can be equivalent as classes and as properties.
  await show("query");
  await update(`INSERT DATA { <${clinic}Tuberculosis> <http://www.w3.org/2002/07/owl#equivalentProperty> <${registry}R11914> }`);
  const kinds = async () => (await search(`${clinic}Tuberculosis`)).map((r) => `${r[2]} ${r[7]}`).join(", ");
  const pairIds = () => evaluate(`[...document.querySelectorAll("#alignment [data-list=pairs]")].map((e) => e.id)`);
  const kindsSeen = [[await kinds(), await size()]];
  check("each of the two has a row and a button of its own", new Set(await pairIds()).size === 2, (await pairIds()).join());
  for (const id of await pairIds()) {
    await click(id);
    kindsSeen.push([await kinds(), await size(), await alert()]);
  }
  check("rejecting removes the axiom of the row", JSON.stringify(kindsSeen) === JSON.stringify([["class Reject, property Reject", `${correspondences + 1} correspondences`], ["class Accept, property Reject", `${correspondences} correspondences`, ""], ["class Accept", `${correspondences - 1} correspondences`, ""]]), JSON.stringify(kindsSeen));
  await fill("align-text", "");
  await show("curators");
  await choose("undo-version", await evaluate(`studio.order.at(-2)`));
  await click("undo");
  check("undoing brings the axiom back with its provenance", (await size()) === `${correspondences} correspondences` && (await alert()) === "", `${await size()} ${await alert()}`);

  // A resource has the name that the version on display gives it.
  const earlier = await evaluate(`studio.head("main").version`);
  await show("query");
  await update(`PREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#> DELETE { <${clinic}Tuberculosis> rdfs:label ?name } INSERT { <${clinic}Tuberculosis> rdfs:label "TB - updated"@en } WHERE { <${clinic}Tuberculosis> rdfs:label ?name }`);
  const later = await evaluate(`studio.head("main").version`);
  await language("cypher");
  await language("sparql");
  const named = [];
  for (const version of [later, earlier, later]) {
    await choose("version", version);
    await fill("query-text", `SELECT ?entity ?label { VALUES ?entity { <${clinic}Tuberculosis> } ?entity <http://www.w3.org/2000/01/rdf-schema#label> ?label }`);
    await click("run-query");
    named.push(...(await cells("#query")).map((r) => r.join(" ")));
  }
  check("an answer names a resource as its version does", named.join() === 'TB - updated (Clinic) "TB - updated"@en,Tuberculosis (Clinic) "Tuberculosis"@en,TB - updated (Clinic) "TB - updated"@en', named.join());
  await choose("version", earlier);
  check("an answer keeps the names of its version when another one is on display", (await cells("#query"))[0][0] === "TB - updated (Clinic)" && (await search("tuberculosis")).some((r) => r[0] === "Tuberculosis (Clinic)") && (await search("tb - updated")).length === 0, JSON.stringify(await cells("#query")));
  await choose("version", later);
  check("a search finds the names of the version", (await search("tb - updated")).map((r) => r[0]).join() === "TB - updated (Clinic)" && (await evaluate(`document.querySelector("#alignment [data-list=pairs]").getAttribute("aria-label")`)).includes("TB - updated = "), JSON.stringify(await search("tb - updated")));
  await fill("align-text", "");
  await show("history");
  await choose("diff-old", earlier);
  await choose("diff-new", later);
  await click("diff");
  const renaming = (await evaluate(`[...document.querySelectorAll("#history .box:last-child tbody tr")].map((row) => [...row.children].slice(0, 2).map((cell) => cell.textContent).join(" "))`)).sort();
  check("a difference has the names of both", renaming.join() === "added TB - updated (Clinic),removed Tuberculosis (Clinic)", renaming.join());
  await show("curators");
  await choose("undo-version", later);
  await click("undo");

  // A figure that cannot be computed is no reason to show nothing.
  await evaluate(`{ window.evaluated = studio.evaluate; window.complained = console.error; console.error = () => {}; studio.evaluate = () => { throw new Error("no score"); }; }`);
  await show("history");
  const without = await evaluate(`[document.getElementById("kpis").textContent, document.querySelector("#history table").tBodies[0].rows.length === studio.order.length]`);
  await show("alignment");
  without.push(await evaluate(`document.getElementById("alignment").textContent`));
  await evaluate(`{ studio.evaluate = window.evaluated; console.error = window.complained; }`);
  await show("alignment");
  check("a part that cannot be drawn says so, and the others are there", without[0].includes("This cannot be shown: no score") && without[1] && without[2].startsWith("AlignmentThis cannot be shown: no score"), JSON.stringify(without));

  // Of several commits in one go, those before a failure stand and are shown.
  await show("curators");
  await evaluate(`studio.m.scenario.alice.push(...["y", "z"].map((o) => ({ message: "a step more", add: [["urn:new", "urn:p", "urn:" + o]] })), { message: "a step that fails", add: [["", "urn:p", "urn:no"]] }); location.hash = "#sources"`);
  await show("curators");
  const steps = await place();
  await click("steps-alice");
  const stands = await evaluate(`({ viewed: document.getElementById("version").value, head: studio.head("alice").version, branch: document.getElementById("branch").value, commits: studio.order.length })`);
  check("of several commits, those before a failure stand and are shown", stands.commits === steps.commits + 2 && stands.viewed === stands.head && stands.branch === "alice" && (await alert()) !== "", `${JSON.stringify([steps, stands])} ${await alert()}`);
  await evaluate(`(() => { studio.m.scenario.alice.pop(); const s = document.getElementById("branch"); s.value = "main"; s.dispatchEvent(new Event("change")); })()`);
  // Changing the language or the example lets go of the answer and its index; so does a failed export
  // of the graph that it was to write.
  await show("query");
  const handles = () => evaluate(`studio.handles().then(JSON.stringify)`);
  await language("cypher");
  const idle = await handles();
  for (let i = 0; i < 2; i++) {
    await language("datalog");
    await click("run-query");
    await click("explain-0");
    check("a Datalog answer explains its facts", (await evaluate(`document.querySelectorAll("#query .why li").length`)) > 1 && (await handles()) !== idle, await alert());
    if (!i) await narrow("an explained Datalog answer");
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
  // What a click on Download would save: the link is not followed, or the browser would put files into
  // somebody's directory.
  await evaluate(`{
    window.saved = [];
    const make = URL.createObjectURL;
    URL.createObjectURL = (blob) => (window.saved.push({ blob }), make.call(URL, blob));
    HTMLAnchorElement.prototype.click = function () { Object.assign(window.saved.at(-1), { name: this.download }); };
  }`);
  const saved = () => evaluate(`(async () => { const { blob, name } = window.saved.at(-1); const text = await blob.text(); return { name, type: blob.type, characters: text.length, lines: text.trimEnd().split("\\n").length }; })()`);
  const figures = {};
  const files = [];
  const counted = [];
  for (const inferred of [false, true]) {
    await evaluate(`document.getElementById("export-inferred").checked = ${inferred}`);
    for (const format of ["turtle", "trig", "ntriples", "nquads", "rdfxml"]) {
      await evaluate(`document.getElementById("export-format").value = "${format}"`);
      await click("run-export");
      (figures[inferred] ??= new Set()).add((await Promise.all(["triples written", inferred ? "triples kept, with the entailments" : "triples kept by the version", "provenance annotations", "triples marked inferred"].map(figure))).join(" "));
      await click("save-export");
      const file = await saved();
      files.push(`${file.name.replace(/^studio-\d+-\d+/, "")} ${file.type}`);
      if (format.startsWith("n")) counted.push([await figure("triples written"), file.lines.toLocaleString("en-US")]);
      const text = await status();
      if (!text.startsWith(`${await figure("triples written")} triples written, ${file.characters.toLocaleString("en-US")} characters in `)) counted.push([text, file.characters]);
    }
  }
  const expected = await evaluate(`(() => {
    const { version, triples, reasoner } = studio.record(document.getElementById("version").value);
    const held = studio.alignmentOf(version).length;
    return [[triples + 4 * held, triples, held, 0], [triples + 4 * held + 3 * reasoner.inferred, triples + reasoner.inferred, held, reasoner.inferred]].map((row) => row.map((n) => n.toLocaleString("en-US")).join(" "));
  })()`);
  check("every format shows the same figures", JSON.stringify([...figures.false, ...figures.true]) === JSON.stringify(expected), JSON.stringify([[...figures.false], [...figures.true], expected]));
  check("an export has as many triples as it says, a line for each", counted.length === 4 && counted.every(([said, lines]) => said === lines), JSON.stringify(counted));
  const types = [".ttl text/turtle", ".trig application/trig", ".nt application/n-triples", ".nq application/n-quads", ".rdf application/rdf+xml"].map((file) => `${file};charset=utf-8`);
  check("a file has the ending and the media type of its format", JSON.stringify(files) === JSON.stringify([...types, ...types.map((file) => `-closure${file}`)]), files.join(", "));
  await choose("export-format", "jsonld");
  await evaluate(`document.getElementById("export-inferred").checked = false`);
  await click("run-export");
  check("JSON-LD refuses annotations rather than dropping them", (await alert()).includes("cannot represent RDF triple terms"), await alert());
  const annotatedVersion = await evaluate(`document.getElementById("version").value`);
  await choose("version", await evaluate("studio.order[0]"));
  await click("run-export");
  await click("save-export");
  const plainFile = await saved();
  check("the original clinic exports as JSON-LD", plainFile.name.endsWith(".jsonld") && plainFile.type === "application/ld+json;charset=utf-8" && await evaluate(`window.saved.at(-1).blob.text().then(text => JSON.parse(text).length > 0)`), await alert());
  await choose("version", annotatedVersion);
  await show("history");
  const rows = await evaluate(`document.querySelector("#history table").tBodies[0].rows.length`);
  check("the history lists every version", rows === (await evaluate(`window.studio.order.length`)), String(rows));

  check("no control loses the focus", lost.length === 0, lost.join(", "));
  for (const view of views) {
    await show(view);
    await t.audit(`accessible names in ${view}`);
    const nameless = await evaluate(`[...document.querySelectorAll("#${view} :is(button, input, select, textarea)")].filter((e) => !e.id).map((e) => e.textContent || e.name)`);
    check(`every control of ${view} can be found again`, nameless.length === 0, nameless.join(", "));
  }

  // The width of a phone: whatever a view shows, the page does not scroll sideways, but wide tables do.
  await click("diff");
  await choose("version", await evaluate(`studio.order.find((v) => studio.record(v).reasoner.unsatisfiable > 0)`));
  await show("reasoning");
  while (await evaluate(`(() => { const b = document.querySelector("#reasoning button[aria-expanded=false]"); b?.click(); return Boolean(b); })()`));
  check("the reasoner explains everything it finds wrong", (await evaluate(`document.querySelectorAll("#reasoning .wide > .why").length`)) > 2);
  for (const view of views) {
    await show(view);
    await narrow(view);
  }
  check("no view is wider than a phone", wide.length === 0, wide.join("; "));
  await show("sources");
  const frame = () => evaluate(`(() => { const f = [...document.querySelectorAll("#sources .wide")].find((e) => e.textContent.startsWith("ShapeTargets")); return { stop: f?.tabIndex, role: f?.getAttribute("role") ?? null, name: f?.getAttribute("aria-label") ?? null, left: f?.scrollLeft }; })()`);
  await t.sleep(100);
  const roomy = await frame();
  await t.emulate({ size: [360, 740] });
  await until(`document.querySelector("#sources [role=region]")`, "a table that scrolls");
  await evaluate(`document.querySelector("#sources [role=region]").focus()`);
  const cramped = await frame();
  await key("ArrowRight");
  await until(`document.activeElement.scrollLeft > 0`, "the table to scroll", 5000);
  check("a table wider than the screen is a stop for Tab that the arrow keys scroll", JSON.stringify([roomy, cramped]) === JSON.stringify([{ stop: -1, role: null, name: null, left: 0 }, { stop: 0, role: "region", name: "SHACL shapes", left: 0 }]), JSON.stringify([roomy, cramped]));
  check("the page loaded its data, worker and the Playground's engine", ["/demo/ontology/data/bundle.json", "/demo/ontology/worker.js", "/playground/chronograph.wasm"].every((p) => t.requests.includes(p)));

  // What somebody has entered or chosen is there again when a view is drawn anew.
  await t.emulate({});
  const drafts = () => evaluate(`["query-text", "query-params"].map((id) => document.getElementById(id).value).join(" ")`);
  await show("query");
  await language("datalog");
  await language("cypher");
  const example = await drafts();
  await fill("query-text", "");
  await fill("query-params", '{"a": "entered"}');
  const kept = [];
  await show("history");
  await show("query");
  kept.push(await drafts());
  await choose("version", earlier);
  kept.push(await drafts());
  check("an empty query keeps its place, and the parameters theirs", kept.join() === ' {"a": "entered"}, {"a": "entered"}' && example.startsWith("MATCH"), kept.join());
  await choose("query-example", "2");
  const picked = await drafts();
  await language("sparql");
  await language("cypher");
  check("until an example or a language is chosen", !picked.includes("entered") && picked !== example && (await drafts()) === example, [picked, await drafts()].join());
  const lists = [];
  for (const [view, id] of [["curators", "merge-from"], ["curators", "merge-into"], ["curators", "undo-version"], ["export", "export-format"], ["history", "diff-old"], ["history", "diff-new"]]) {
    await show(view);
    await choose(id, await evaluate(`[...document.getElementById("${id}").options].filter((o) => !o.selected).at(-1).value`));
    const before = await evaluate(`document.getElementById("${id}").value`);
    // Another view, and an action in the same one.
    await show("sources");
    await show(view);
    const after = [await evaluate(`document.getElementById("${id}").value`)];
    if (view === "curators") {
      await click("view-branch-main");
      after.push(await evaluate(`document.getElementById("${id}").value`));
    }
    if (after.some((value) => value !== before)) lists.push(`${id}: ${before}, ${after}`);
  }
  for (const [view, id] of [["export", "export-inferred"], ["alignment", "align-structural"]]) {
    await show(view);
    await evaluate(`document.getElementById("${id}").click()`);
    const before = await evaluate(`document.getElementById("${id}").checked`);
    await show("sources");
    await show(view);
    if ((await evaluate(`document.getElementById("${id}").checked`)) !== before) lists.push(id);
  }
  check("a list stays where somebody has put it", lists.length === 0, lists.join("; "));

  // The curators' steps in another order, on a page of its own: merging without the repair causes nothing.
  await t.open("demo/ontology/index.html?again#curators");
  await until(`location.search === "?again" && document.getElementById("status")?.textContent.startsWith("Ready")`, "the pipeline");
  await click("step-alice-0");
  await click("merge");
  check("classes that were unsatisfiable before a merge are not laid to it", /^Merged alice into main .*6 classes were unsatisfiable before this merge:.*Appendix \(Clinic\), in main \(1:2\) and alice \(1:3\) · Explain.*2 classes that were unsatisfiable before are satisfiable now: Tuberculosis \(Clinic\), TB \(Registry\)\.$/.test(await outcome()) && !/coherent|axioms from both|Undo one/.test(await outcome()), await outcome());
  await click("step-bob-0");
  await click("steps-bob");
  check("a curator who starts from a merge can do every step", (await evaluate(`studio.pendingSteps("bob").length`)) === 0 && (await alert()) === "", await alert());
  // An edge cannot hold an annotation with an IRI. It is shown beside a conflict all the same.
  await click("steps-alice");
  await choose("branch", "bob");
  await show("query");
  await update(`INSERT { ?r <${attr}source> <urn:report> } WHERE { ?r <${attr}provenance> "bob" ; <${attr}confidence> ?c FILTER(?c < 1) }`);
  await show("curators");
  for (const from of ["alice", "bob"]) {
    await choose("merge-from", from);
    await choose("merge-into", "main");
    await click("merge");
  }
  check("a conflict shows what the versions say in triples, too", JSON.stringify((await conflict()).sides) === JSON.stringify(['confidence 1.0; matcher "curator"; provenance "alice"', 'confidence 0.95; matcher "curator"; provenance "bob"; source <urn:report>']), JSON.stringify(await conflict()));
  await evaluate(`document.getElementById("keep-0-ours").click()`);
  await click("resolve");
  check("and the side that gives way gives up all of it", (await alert()) === "" && (await evaluate(`studio.query("sparql", studio.head("main").version, "SELECT ?s { ?s <${attr}provenance> 'bob' ; <${attr}source> ?report }").then(r => r.rows.length)`)) === 0, `${await status()} ${await alert()}`);

  // A side that has withdrawn a triple still says something about it: the annotation that it left, which is part
  // of the choice, and what a reifier with a name says, which merges whichever side is kept.
  await t.open("demo/ontology/index.html?beside#query");
  await until(`location.search === "?beside" && document.getElementById("status")?.textContent.startsWith("Ready")`, "the pipeline");
  const write = async (branch, text) => {
    await show("query");
    await choose("branch", branch);
    await update(text);
    await show("curators");
  };
  await write("main", 'INSERT DATA { <urn:x> <urn:p> <urn:y> {| <urn:source> "base" |} . <urn:x> <urn:other> <urn:y> . <urn:z> <urn:p> <urn:y> {| <urn:note> "one" |} {| <urn:note> "two" |} }');
  await click("step-alice-0");
  await write("main", `DELETE WHERE { <urn:x> <urn:p> ?o } ; DELETE DATA { <urn:z> <urn:p> <urn:y> } ; INSERT DATA { <urn:person> <http://www.w3.org/1999/02/22-rdf-syntax-ns#reifies> <<( <urn:x> <urn:p> <urn:y> )>> ; <urn:note> "on main" }`);
  await write("alice", 'DELETE { ?r <urn:source> "base" } INSERT { ?r <urn:source> "alice" } WHERE { ?r <urn:source> "base" } ; DELETE { ?r ?p ?o } WHERE { ?r <urn:note> "one" ; ?p ?o }');
  await choose("merge-from", "alice");
  await choose("merge-into", "main");
  await click("merge");
  const table = await evaluate(`[...document.querySelectorAll("#curators table")].find((e) => e.caption?.textContent === "Conflicts").innerHTML && [...[...document.querySelectorAll("#curators table")].find((e) => e.caption?.textContent === "Conflicts").tBodies[0].rows].map((row) => [...row.cells].slice(0, 4).map((cell) => cell.innerText.trim().replace(/\\n+/g, " / ")))`);
  check("a side without the triple shows what it says about it, apart from what merges by itself", JSON.stringify(table[0]) === JSON.stringify(["<urn:x> <urn:p> <urn:y>", 'urn:source "base"', 'absent, but annotated: urn:source "base" / beside it: urn:note "on main"', 'urn:source "alice"']), JSON.stringify(table));
  check("the base has its annotations in triples, too", JSON.stringify(table[1]) === JSON.stringify(["<urn:z> <urn:p> <urn:y>", 'urn:note "one"; urn:note "two"', 'absent, but annotated: urn:note "one"; urn:note "two"', 'urn:note "two"']), JSON.stringify(table));
  check("the page says what merges by itself", await evaluate(`/What stands beside a triple is said by others and merges by itself/.test(document.getElementById("curators").textContent)`));
  await evaluate(`document.querySelectorAll("#curators input[value=theirs]").forEach((e) => e.click())`);
  await click("resolve");
  const notes = await evaluate(`studio.query("sparql", studio.head("main").version, "SELECT ?r ?p ?o { ?r <http://www.w3.org/1999/02/22-rdf-syntax-ns#reifies> <<( <urn:x> <urn:p> <urn:y> )>> ; ?p ?o FILTER(!isTRIPLE(?o)) } ORDER BY ?o").then(r => r.rows.map(([r, ...rest]) => [r.startsWith("_:") ? "own" : r, ...rest].join(" ")).join())`);
  check("it is there after the merge, and the annotation is that of the side that was kept", notes === 'own urn:source "alice",urn:person urn:note "on main"' && (await evaluate(`studio.holds(studio.head("main").version, ["urn:x", "urn:p", "urn:y"])`)) && (await alert()) === "", `${notes} ${await status()} ${await alert()}`);

  // The pairs that the aligner missed are those of the reference that it does not propose, whatever a version holds.
  await show("alignment");
  await choose("branch", "main");
  await choose("align-filter", "missed");
  const missing = () => evaluate(`[document.querySelectorAll("#alignment [data-list=pairs]").length, studio.candidateEvaluation.false_negatives, document.querySelectorAll("#alignment .scroll tr.held").length]`);
  const misses = [await missing()];
  await evaluate(`(() => { const e = document.getElementById("align-threshold"); e.value = "1"; e.dispatchEvent(new Event("change", { bubbles: true })); })()`);
  await click("run-align");
  misses.push(await missing());
  await click(await evaluate(`document.querySelector("#alignment tr:not(.held) [data-list=pairs]").id`));
  misses.push(await missing());
  await click(await evaluate(`document.querySelector("#alignment tr.held [data-list=pairs]").id`));
  misses.push(await missing());
  check("the pairs that the aligner missed are as many as its score says, before and after a decision", misses.every(([shown, counted]) => shown === counted) && misses[1][0] > misses[0][0] && misses[1][2] > 0 && misses[2][2] === misses[1][2] + 1 && misses[3][2] === misses[1][2] && (await alert()) === "", `${JSON.stringify(misses)} ${await alert()}`);

  // A long difference says how much of it is shown, and the rest is one click away.
  await show("history");
  const compared = async (old, now) => {
    await choose("diff-old", await evaluate(`studio.order[${old}]`));
    await choose("diff-new", await evaluate(`studio.order[${now}]`));
    await click("diff");
  };
  const listed = () => evaluate(`(() => {
    const table = [...document.querySelectorAll("#history table")].at(-1);
    return { caption: table.caption.textContent, rows: table.tBodies[0].rows.length, last: [...table.tBodies[0].rows].at(-1).innerText.replace(/\\s+/g, " ").trim(), more: document.getElementById("diff-all")?.textContent ?? "" };
  })()`);
  await compared(1, 2);
  const [reports, integrated] = await evaluate(`studio.order.slice(1, 3)`);
  const changes = await evaluate(`studio.diff(studio.order[1], studio.order[2]).then(d => d.length)`);
  const count = changes.toLocaleString("en-US");
  const part = await listed();
  await click("diff-all");
  const complete = await listed();
  const [u, , v] = await evaluate(`studio.diff(studio.order[1], studio.order[2]).then(d => d.at(-1).triple)`);
  check("a difference that is cut says so", changes > 1000 && part.rows === 1000 && part.caption === `${count} changes from ${reports} to ${integrated}, the first 1,000 shown` && part.more === `Show all ${count} changes`, JSON.stringify(part));
  check("and the rest can be shown", complete.rows === changes && complete.caption === `${count} changes from ${reports} to ${integrated}` && complete.more === "" && complete.last.includes(await evaluate(`studio.name(${JSON.stringify(u)}, studio.order[2])`)) && complete.last.includes(await evaluate(`studio.name(${JSON.stringify(v)}, studio.order[2])`)) && (await focus()) === "diff", `${JSON.stringify(complete)} ${await focus()}`);
  await write("main", "INSERT DATA { GRAPH <urn:graph> { <urn:a> <urn:p> <urn:b> } }");
  await show("history");
  await compared(await evaluate(`studio.order.indexOf(studio.head("main").parentVersion)`), await evaluate(`studio.order.length - 1`));
  const short = await listed();
  check("a short one is there as a whole, with the graph of a triple", short.rows === 1 && short.more === "" && /^1 change from \S+ to \S+$/.test(short.caption) && short.last === "added <urn:a> <urn:p> in <urn:graph> <urn:b> no annotations", JSON.stringify(short));

  // The box offers what the engine can undo on the branch, an undo as well, and suggests the last commit.
  await write("alice", "INSERT DATA { <urn:test> <urn:p> <urn:hers> }");
  await write("main", 'INSERT DATA { <urn:test> <urn:p> "keep me" }');
  const undoing = () => evaluate(`(() => {
    const offered = [...document.getElementById("undo-version").options].map((o) => o.value);
    return { offered: offered.join(), contained: studio.order.filter((v) => studio.undoable("main").has(v)).join(), hers: offered.includes(studio.head("alice").version), chosen: document.getElementById("undo-version").value, head: studio.head("main").version, digest: studio.head("main").digest };
  })()`);
  const undone = [await undoing()];
  for (let i = 0; i < 2; i++) {
    await click("undo");
    undone.push(await undoing());
  }
  check("a commit can be undone, and the undo, too", undone.every((x) => x.offered === x.contained && !x.hers && x.chosen === x.head) && undone[1].digest !== undone[0].digest && undone[2].digest === undone[0].digest && /^Undo: Undo: SPARQL update/.test(await status()) && (await alert()) === "", `${JSON.stringify(undone)} ${await status()} ${await alert()}`);

  await show("repair");
  await click("compute-repair");
  await show("query");
  await language("sparql");
  const ask = "ASK { <urn:watch> <urn:p> <urn:o> }";
  await fill("query-text", ask);
  await click("watch");
  await update("INSERT DATA { <urn:watch> <urn:p> <urn:o> }");
  const stateBeforeStop = () => evaluate(`JSON.stringify([studio.order.map(v => [v, studio.record(v).digest]), [...studio.branches]])`);
  const confirmed = await stateBeforeStop();
  await t.emulate({ size: [360, 740], features: { "prefers-color-scheme": "dark" } });
  check("stop is not offered while idle", await evaluate(`!document.getElementById("stop").checkVisibility()`));
  const largeJoin = async () => {
    await fill("query-text", "SELECT (COUNT(*) AS ?n) { ?a ?b ?c . ?d ?e ?f . ?g ?h ?i }");
    await evaluate(`document.getElementById("run-query").click()`);
    await until(`!document.getElementById("stop").hidden && document.getElementById("stop").dataset.running === "ask"`, "the worker started the large join");
  };
  await largeJoin();
  check("stop is visible and ready for the keyboard in dark mode on a phone", await evaluate(`document.activeElement.id === "stop" && document.activeElement.checkVisibility() && document.activeElement.getBoundingClientRect().left >= 0`));
  await t.key("Enter");
  await until(`document.getElementById("studio").getAttribute("aria-busy") === "false"`, "history replay");
  check("stop restores the branches, versions, content and watch, without a late answer", (await status()).startsWith("Stopped") && confirmed === await stateBeforeStop() && await evaluate(`studio.watch.version === studio.head().version && !studio.result`), await alert());
  await update("DELETE DATA { <urn:watch> <urn:p> <urn:o> }");
  const watched = await cells("#query .wide");
  check("ASK gains and loses the true row across a restart", watched.length === 2 && watched[0][3] === "true" && watched[1][4] === "true" && watched.every((r) => r[2]), JSON.stringify(watched));
  await fill("query-text", ask);
  await click("query-history");
  await narrow("query spans");
  check("the history and watch fit on a phone", !wide.length, wide.join(", "));
  await t.audit("accessible names in the query history");
  await on("since-0");
  await key("Enter");
  check("a keyboard user can open the start of a span", await evaluate(`document.getElementById("version").value === studio.watch.feed[0].version`));
  await click("run-query");
  check("the answer there agrees with the span", await evaluate(`studio.result.rows[0][0] === true`));
  await click("until-0");
  await click("run-query");
  check("the end opens the first version without it", await evaluate(`studio.result.rows[0][0] === false && studio.result.version === studio.watch.feed[1].version`));
  await fill("query-text", "SELECT ?s {");
  await click("watch");
  check("a query that fails leaves the watch before it", (await alert()) !== "" && await evaluate(`studio.watch.text`) === ask, await alert());
  await fill("query-text", "SELECT ?s { ?s <urn:p>+ <urn:destination> }");
  await click("watch");
  check("one click watches another query in the place of the one before", await evaluate(`studio.watch.text`) === "SELECT ?s { ?s <urn:p>+ <urn:destination> }", `${await status()} ${await alert()}`);
  await update("INSERT DATA { <urn:via> <urn:p> <urn:destination> }");
  const [rebuilt] = await cells("#query .wide");
  check("a path is evaluated afresh and the feed explains why", rebuilt?.[2] === "rebuild" && rebuilt[3].includes("urn:via") && rebuilt[6] !== "–", JSON.stringify(rebuilt));
  await language("datalog");
  await click("stop-watch");
  check("a watch can be stopped whatever language the editor has", (await status()) === "Stopped watching." && await evaluate(`!studio.watch && !document.getElementById("stop-watch")`), `${await status()} ${await alert()}`);
  await language("cypher");
  await fill("query-text", "MATCH (n) WHERE id(n) = $id RETURN $value AS number");
  await fill("query-params", '{"id":"urn:via","value":1.0}');
  await click("query-history");
  const [ongoing] = await cells("#query .wide");
  check("Cypher spans keep the parameters and mark an open end", ongoing?.[0] === "1.0" && ongoing[1] === rebuilt[0] && ongoing[2] === `Still present at ${rebuilt[0]}`, JSON.stringify(ongoing));
  await show("export");
  for (const [format, data] of [
    ["jsonld", '{"@id":"urn:jsonld","urn:p":{"@id":"urn:o"}}'],
    ["rdfxml", '<rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#" xmlns:x="urn:"><rdf:Description rdf:about="urn:rdfxml"><x:p rdf:resource="urn:o"/></rdf:Description></rdf:RDF>'],
  ]) {
    await choose("import-format", format);
    await fill("import-text", data);
    await click("run-import");
    check(`${format} adds a triple`, await evaluate(`studio.holds(studio.head().version, ["urn:${format}", "urn:p", "urn:o"])`), await alert());
  }
  check("an import that leaves nothing out says nothing about it", await evaluate(`!document.getElementById("import-dropped")`) && !(await status()).includes("left out"), await status());
  await choose("import-format", "jsonld");
  await fill("import-text", '{"@id":"urn:jsonld","urn:p":"o",\n"name":"Ada"}');
  await click("run-import");
  const omitted = await cells("#import-dropped");
  check("an import says what it left out", (await status()).endsWith(" · 1 statement left out") && JSON.stringify(omitted) === '[["unmapped property","name","2","1"]]', `${await status()} ${JSON.stringify(omitted)} ${await alert()}`);
  await narrow("import report");
  check("the report of an import fits on a phone", !wide.length, wide.join(", "));

  // A property can have a resource as its value, which is called by its name in the version of its side.
  await show("history");
  await evaluate(`{
    const { diff } = studio;
    const value = { "urn:about": { "@id": "http://clinic.example/onto#Lung" } };
    studio.diff = async () => { studio.diff = diff; return [{ kind: "annotated", triple: ["urn:a", "urn:p", "urn:b"], before: value, after: value }]; };
  }`);
  await click("diff");
  const [naming] = await cells("#history .scroll:last-of-type");
  check("an annotation that names a resource is shown in a comparison", naming?.[4]?.match(/Lung/g)?.length === 2 && (await alert()) === "", `${JSON.stringify(naming)} ${await alert()}`);
  const imported = await stateBeforeStop();
  await show("query");
  await language("sparql");
  await largeJoin();
  await evaluate(`{
    const Worker = window.Worker;
    window.Worker = class { constructor() { window.Worker = Worker; throw new Error("worker unavailable"); } };
    document.getElementById("stop").click();
  }`);
  await until(`document.getElementById("alert").textContent.includes("worker unavailable")`, "failure to restart");
  check("the journal is available for another attempt", await evaluate(`document.getElementById("stop").checkVisibility() && document.getElementById("stop").textContent.includes("Retry")`));
  await evaluate(`document.getElementById("stop").click()`);
  await until(`document.getElementById("studio").getAttribute("aria-busy") === "false"`, "retry");
  check("a retry restores the imports too", (await alert()) === "" && imported === await stateBeforeStop() && await evaluate(`studio.holds(studio.head().version, ["urn:jsonld", "urn:p", "urn:o"])`), await alert());
});
