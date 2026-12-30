// Headless browser check of the Playground on the built site (see browser.mjs).
//
//   node tests/site/playground_browser.mjs [site directory, default build/site]
//
// It works the page through its own controls, with the real engine: IDs and keys that a form could
// change on the way (spaces, line breaks, quotes), numbers that a display could change (infinities,
// -0, 1.0), files that arrive late or not at all, the live index, the picture of loops, opposite
// arcs and flows, the parallel edges of a multigraph, edits that are staged, unstaged, committed,
// reverted and merged in any order, calls that take too long and are stopped, documents in RDF, and
// everything again from the keyboard alone, with names and roles. What a commit holds is read back from the file that the page offers for
// download, by an engine of its own. The functions for values, shapes and marks have tests of
// their own (tests/wasm/playground.mjs).

import { readFileSync } from "node:fs";
import { join } from "node:path";
import { load } from "../../site/playground/chronograph.js";
import { formatValue, parseJson } from "../../site/playground/values.js";
import { browserChecks } from "./browser.mjs";

const site = process.argv[2] ?? "build/site";
const page = { name: "playground", site, needs: ["playground/index.html", "playground/chronograph.wasm"], size: [1440, 900] };

/** Runs in the page before its scripts: what the checks do there again and again. */
const HELPERS = `
  window.$ = (selector) => document.querySelector(selector);
  window.all = (selector) => [...document.querySelectorAll(selector)];
  window.act = {
    /** Resolves when the page has done all that it was asked to do. */
    async idle() {
      while ($("#main").dataset.busy) await new Promise((r) => setTimeout(r));
    },
    /** Presses a button, waits, and so on for each of them. */
    async click(...buttons) {
      for (const button of buttons) {
        button.click();
        await act.idle();
      }
    },
    /** What the steps give for one item after the other. */
    async each(items, steps) {
      const out = [];
      for (const item of items) out.push(await steps(item, out.length));
      return out;
    },
    /** Fills in the fields of a form and presses one of its buttons. */
    submit(form, button, values = {}) {
      const f = $(form);
      for (const [name, value] of Object.entries(values)) {
        const field = f.elements.namedItem(name);
        field.value = value;
        const radio = field instanceof RadioNodeList && [...field].find((r) => r.checked);
        (radio || field).dispatchEvent(new Event(radio ? "change" : "input", { bubbles: true }));
      }
      f.requestSubmit(f.elements.namedItem(button));
      return act.idle();
    },
    sample(key) {
      $("#sample").value = key;
      return act.click($("#load-sample"));
    },
    async commit() {
      $("#form-commit").requestSubmit(document.querySelector("#form-commit [name=commit]"));
      await act.idle();
      return $("#status").textContent;
    },
    async query(text) {
      $("#query-text").value = text;
      await act.click($("#run-query"));
      return all("#query-result tbody tr").map((r) => [...r.cells].map((c) => c.textContent));
    },
    /** A snapshot file with these edits, made by the page's engine. */
    async file(name, edits, options = {}) {
      const { snapshot } = await chronograph.create({ ...options, edits });
      const { data } = await chronograph.call("to_bytes", { snapshot });
      await chronograph.release([snapshot]);
      return new File([Uint8Array.from(atob(data), (c) => c.charCodeAt(0))], name);
    },
    choose(file) {
      const transfer = new DataTransfer();
      transfer.items.add(file);
      $("#import").files = transfer.files;
      $("#import").dispatchEvent(new Event("change"));
    },
    async open(name, edits, options) {
      act.choose(await act.file(name, edits, options));
      while (!$("#status").textContent.startsWith("Opened " + name)) await new Promise((r) => setTimeout(r, 20));
      await act.idle();
    },
    /** The viewed version as the page offers it for download, in base64. */
    async download() {
      act.saved = null;
      await act.click($("#export"));
      const bytes = new Uint8Array(await act.saved.arrayBuffer());
      return btoa(Array.from(bytes, (b) => String.fromCharCode(b)).join(""));
    },
    handles: () => chronograph.call("handles"),
  };
  // Nothing is written to the machine that runs the checks.
  const { createObjectURL } = URL;
  URL.createObjectURL = (blob) => { act.saved = blob; return createObjectURL(blob); };
  const { click } = HTMLAnchorElement.prototype;
  HTMLAnchorElement.prototype.click = function () { if (this.download) act.name = this.download; else click.call(this); };
`;

const same = (a, b) => JSON.stringify(a) === JSON.stringify(b);

/** A merge with conflicts shows them, and what the user chooses is what it keeps. */
async function conflicts({ evaluate, emulate, check }, { saved }) {
  const branches = (edits) => evaluate(`(async () => {
    const [base, ours, theirs] = ${JSON.stringify(edits)};
    await act.open("conflict.cgs", base.edits, base.options);
    window.to = async (name) => { $("#branch").value = name; $("#branch").dispatchEvent(new Event("change")); await act.idle(); };
    window.weigh = async (weight, more = {}) => { await act.submit("#form-edge", "set", { u: "a", v: "b", weight, attrs: "", ...more }); await act.commit(); };
    window.merge = async () => { $("#merge-from").value = "other"; await act.click($("#merge")); };
    window.panel = () => ({ shown: Boolean($("#conflicts").offsetParent), rows: all("#conflicts tbody tr").map((r) => [...r.cells].slice(0, 4).map((c) => c.textContent)), status: $("#status").textContent, versions: all("#graph-log .commit").length });
    window.keep = (i, value, text) => {
      if (text === undefined) return document.querySelector("#conflicts [name=keep-" + i + "][value=" + value + "]").click();
      const own = all("#conflicts tbody tr")[i].querySelector(".own");
      own.value = text;
      own.dispatchEvent(new Event("input", { bubbles: true }));
    };
    await act.submit("#form-branch", "", { name: "other" });
    await weigh(theirs, base.more);
    await to("main");
    await weigh(ours, base.more);
    await merge();
  })()`);
  const plain = { edits: [{ op: "add_node", id: "a" }, { op: "add_node", id: "b" }, { op: "add_edge", u: "a", v: "b", weight: 1 }] };
  await branches([plain, "2", "3"]);
  const found = await evaluate(`[panel(), document.activeElement.id, $("#conflicts-title").textContent, all("#conflicts th").map((e) => e.textContent)]`);
  check("a merge with a conflict shows base, ours and theirs, and changes nothing", found[0].shown && same(found[0].rows, [["edge a → b", "weight 1", "weight 2", "weight 3"]]) && found[0].status.startsWith("1 conflict: nothing was merged yet") && found[1] === "conflicts-title" && found[2] === "Merge of other into main" && same(found[3], ["Element", "Base", "main", "other", "Keep"]), JSON.stringify(found));
  await emulate({ size: [320, 740] });
  const narrow = await evaluate(`[document.documentElement.scrollWidth, all("#conflicts button").every((b) => b.getBoundingClientRect().right <= 320)]`);
  await emulate({ size: page.size });
  check("the conflicts fit a phone", narrow[0] <= 320 && narrow[1], JSON.stringify(narrow));
  const away = await evaluate(`(async () => { keep(0, "value", "x"); await act.click($("#resolve")); const bad = $("#conflicts-error").textContent; await to("other"); const other = panel().shown; await to("main"); return [bad, other, panel().shown, $("#conflicts .own").value]; })()`);
  check("a value that is none is refused, and what was typed is there again after a look at another branch", away[0].startsWith("Conflict 1:") && !away[1] && away[2] && away[3] === "x", JSON.stringify(away));
  const own = await evaluate(`(async () => { keep(0, "value", "7"); await act.click($("#resolve")); return [panel(), $("#conflicts").hidden]; })()`);
  const weight = (await saved()).edges[0].weight;
  check("a value of one's own settles the conflict", weight === 7 && own[1] && own[0].versions === found[0].versions + 1 && own[0].status.startsWith("Merged “other” into “main” (three-way merge). 1 conflict settled"), JSON.stringify([own, weight]));
  const sides = [];
  for (const side of ["ours", "theirs"]) {
    await branches([plain, "2", "3"]);
    await evaluate(`keep(0, "${side}"); await act.click($("#resolve"))`);
    sides.push((await saved()).edges[0].weight);
  }
  check("so does either side", same(sides, [2, 3]), JSON.stringify(sides));
  await branches([plain, "2", "3"]);
  const moved = await evaluate(`(async () => {
    keep(0, "theirs");
    await weigh("4");
    const text = $("#conflicts").textContent;
    await act.click($("#merge-again"));
    const again = panel();
    await act.click($("#conflicts-cancel"));
    return [text, again, panel()];
  })()`);
  check("after another commit the panel asks to merge again, and giving up changes nothing", moved[0].includes("Since then, main has moved on to v") && same(moved[1].rows, [["edge a → b", "weight 1", "weight 4", "weight 3"]]) && !moved[2].shown && moved[2].versions === moved[1].versions, JSON.stringify(moved));
  await branches([{ edits: [...plain.edits.slice(0, 2), { op: "add_parallel_edge", u: "a", v: "b", key: "rail", weight: 1 }], options: { multigraph: true }, more: { key: "rail" } }, "2", "3"]);
  const parallel = await evaluate(`(async () => { const { rows } = panel(); keep(0, "theirs"); await act.click($("#resolve")); return [rows, $("#conflicts").hidden]; })()`);
  const kept = (await saved()).parallel.map((e) => [e.key, e.weight]);
  check("a conflict about a parallel edge is settled as well", parallel[0].length === 1 && parallel[0][0][0].startsWith("parallel edge a → b, key rail") && parallel[1] && same(kept, [["rail", 3]]), JSON.stringify([parallel, kept]));
}

/** Edits of a multigraph: each holds what the user changed and nothing else, whatever is staged,
 * unstaged, committed, reverted or merged around it, and the form shows the edge as it is. */
async function staging({ evaluate, check }, { engine, saved }) {
  const form = () => evaluate(`Object.fromEntries(["u", "v", "key", "weight", "attrs"].map((name) => [name, $("#form-edge").elements[name].value]))`);
  const pick = (key) => evaluate(`all("#parallel button").find((e) => e.textContent === ${JSON.stringify(key)}).click()`);
  const edgeForm = (button, values) => evaluate(`act.submit("#form-edge", "${button}", ${JSON.stringify(values)})`);
  const fare = (value, key = "rail") => evaluate(`act.submit("#form-attr", "set", { kind: "edge", u: "a", v: "b", parallel: "${key}", key: "fare", value: "${value}" })`);
  const unstage = (i) => evaluate(`all("#pending button")[${i}].click()`);
  const list = () => evaluate(`({ edges: all("#parallel li").map((e) => e.textContent), staged: all("#pending li").map((e) => e.firstChild.textContent), why: all("#pending .why").map((e) => e.textContent) })`);
  const railway = async (attrs = { fare: 11 }) => {
    await evaluate(`act.open("rail.cgs", [{ op: "add_node", id: "a" }, { op: "add_node", id: "b" }, { op: "add_parallel_edge", u: "a", v: "b", key: "rail", weight: 10, attrs: ${JSON.stringify(attrs)} }], { multigraph: true })`);
    await evaluate(`$("#tab-edit").click(); await act.submit("#form-branch", "", { name: "spare" }); $("#branch").value = "main"; $("#branch").dispatchEvent(new Event("change"))`);
    await evaluate(`for (const name of ["u", "v", "key"]) { const f = $("#form-edge").elements[name]; f.value = { u: "a", v: "b", key: "" }[name]; f.dispatchEvent(new Event("input", { bubbles: true })); }`);
  };
  const held = async () => (await saved()).parallel.map((e) => [e.key, e.weight, formatValue(e.attrs)]);
  await railway({ fare: 5 });
  await pick("rail");
  await fare(99);
  const followed = await form();
  await edgeForm("set", { weight: "20" });
  const two = await list();
  await evaluate("act.commit()");
  check("a new weight sent from a form that was filled before keeps a staged attribute", followed.attrs === '{"fare": 99}' && same(two.staged, ["~ edge (a → b [rail]).fare = 99", "~ weight a → b [rail] = 20"]) && same(await held(), [["rail", 20, '{"fare": 99}']]), JSON.stringify([followed, two, await held()]));
  await edgeForm("set", { attrs: '{"seats": 3}' });
  await edgeForm("set", { weight: "21", attrs: "" });
  await evaluate("act.commit()");
  const replaced = await held();
  await edgeForm("set", { attrs: "{}" });
  const nothing = await evaluate(`await act.submit("#form-edge", "set", { weight: "21", attrs: "{}" }), $("#status").textContent`);
  const bad = await evaluate(`act.each(["9007199254740993", "[1]"], async (attrs, i) => { await act.submit(i ? "#form-edge" : "#form-node", i ? "set" : "add", i ? { attrs } : { node: "n", attrs }); return $("#status").textContent; })`);
  await evaluate("act.commit()");
  check("the attributes as a whole can still be replaced, kept with an empty field, and removed with {}", same([replaced, await held()], [[["rail", 21, '{"seats": 3}']], [["rail", 21, "{}"]]]) && nothing.startsWith("there is nothing to set") && same(bad, ["9007199254740993", "[1]"].map((x) => `Attributes must be a JSON object, not ${x}`)), JSON.stringify([replaced, await held(), nothing, bad]));
  const orders = [];
  for (const first of ["weight", "fare"]) {
    for (const taken of [0, 1]) {
      await railway();
      await pick("rail");
      for (const what of first === "weight" ? ["weight", "fare"] : ["fare", "weight"]) await (what === "weight" ? edgeForm("set", { weight: "23" }) : fare(41));
      await unstage(taken);
      const shown = [(await form()).weight, (await form()).attrs];
      await evaluate("act.commit()");
      orders.push([(first === "weight") === (taken === 0) ? "fare" : "weight", ...(await held())[0].slice(1), ...shown]);
    }
  }
  check("an edit that is unstaged leaves nothing behind, in either order", orders.every(([left, ...rest]) => same(rest, left === "fare" ? [10, '{"fare": 41}', "10", '{"fare": 41}'] : [23, '{"fare": 11}', "23", '{"fare": 11}'])), JSON.stringify(orders));

  await railway();
  await pick("rail");
  await edgeForm("set", { weight: "20" });
  await evaluate("act.commit()");
  await evaluate(`$("#revert").click()`);
  const reverted = [(await list()).edges, (await form()).weight, (await held())[0][1]];
  await evaluate(`$("#branch").value = "spare"; $("#branch").dispatchEvent(new Event("change"))`);
  await edgeForm("set", { weight: "30", attrs: '{"fare": 12}' });
  await evaluate("act.commit()");
  await evaluate(`$("#branch").value = "main"; $("#branch").dispatchEvent(new Event("change"))`);
  const before = await form();
  await evaluate(`$("#merge").click()`);
  const merged = [(await list()).edges, await form()];
  await pick("rail");
  check("after a revert, a checkout and a merge the list and the form show the graph as it is", same(reverted, [['rail 10 {"fare": 11}'], "10", 10]) && before.weight === "10" && same(merged, [['rail 30 {"fare": 12}'], { u: "a", v: "b", key: "rail", weight: "30", attrs: '{"fare": 12}' }]) && same(await form(), merged[1]) && same(await held(), [["rail", 30, '{"fare": 12}']]), JSON.stringify([reverted, before, merged]));

  await edgeForm("add", { key: "", weight: "7", attrs: "" });
  await pick("1");
  await edgeForm("set", { weight: "8" });
  await fare(1, "1");
  await unstage(0);
  const lost = await list();
  const refused = await evaluate("act.commit()");
  const none = await held();
  await unstage(0);
  await unstage(0);
  await fare(13);
  const accepted = await evaluate("act.commit()");
  check("edits of an edge that is not staged any more are marked with the reason, and not committed", same(lost.why, Array(2).fill("no edge with the key 1 connects a and b")) && lost.edges.length === 1 && refused === "Nothing was committed. no edge with the key 1 connects a and b" && same(none, [["rail", 30, '{"fare": 12}']]) && accepted.startsWith("Committed") && same(await held(), [["rail", 30, '{"fare": 13}']]), JSON.stringify([lost, refused, none, accepted]));
  await evaluate(`await act.sample("empty"); for (const node of ["a", "n1", "n12"]) await act.submit("#form-node", "add", { node, attrs: "" }); await act.submit("#form-edge", "add", { u: "a", v: "n1", weight: "7" }); act.submit("#form-edge", "set", { u: "n1", v: "n12", weight: "9" })`);
  const places = () => evaluate(`Object.fromEntries(all("#world g[data-id]").map((g) => [g.dataset.id, g.getAttribute("transform")]))`);
  const apart = await places();
  const missing = await evaluate("act.commit()");
  const why = (await list()).why;
  await unstage(4);
  await evaluate("act.commit()");
  const typed = await evaluate(`["n", "n1", "n12", "n1"].map((v) => { const f = $("#form-edge").elements; f.v.value = v; f.u.value = "a"; f.v.dispatchEvent(new Event("input", { bubbles: true })); return f.weight.value; })`);
  const written = await evaluate(`(async () => { const f = $("#form-edge").elements; f.weight.value = "5"; f.weight.dispatchEvent(new Event("input", { bubbles: true })); await act.submit("#form-node", "add", { node: "n2" }); f.v.value = "n12"; f.v.dispatchEvent(new Event("input", { bubbles: true })); const kept = f.weight.value; await act.submit("#form-edge", "add"); await act.commit(); return [kept, $("#status").textContent.slice(0, 9)]; })()`);
  const content = await saved();
  const kept = await places();
  check("staged nodes have places of their own, where they stay after the commit", new Set(Object.values(apart)).size === 3 && Object.keys(apart).every((id) => kept[id] === apart[id]), JSON.stringify([apart, kept]));
  check("the edit that the engine refuses has its reason in the list", missing.startsWith("Nothing was committed. EdgeNotFoundError") && why.length === 1 && missing.endsWith(why[0]), JSON.stringify([missing, why]));
  check("a name that is passed while typing leaves no weight behind, and what is written stays until it is staged", same(typed, ["9", "7", "9", "7"]) && same(written, ["5", "Committed"]) && same(content.edges.map((e) => [e.u, e.v, e.weight]), [["a", "n1", 7], ["a", "n12", 5]]), JSON.stringify([typed, written, content.edges]));

  // Whatever is staged, unstaged, committed, reverted, merged and checked out: the page shows and
  // saves what the other engine makes of the same edits when it gets them one by one.
  const start = [..."abc"].map((id) => ({ op: "add_node", id })).concat([["a", "b", "rail", 10, { fare: 11 }], ["a", "b", "air", 1, { fare: 20, seats: 2 }], ["b", "c", "rail", 3, {}]].map(([u, v, key, weight, attrs]) => ({ op: "add_parallel_edge", u, v, key, weight, attrs })));
  await evaluate(`act.open("random.cgs", ${JSON.stringify(start)}, { multigraph: true })`);
  await evaluate(`$("#tab-edit").click(); act.submit("#form-branch", "", { name: "other" })`);
  const twin = { branch: "other", staged: [], heads: {} };
  twin.heads.main = twin.heads.other = engine.create({ multigraph: true, edits: start });
  const between = (rec, u, v) => engine.call("content", { snapshot: rec.snapshot, typed: true }).parallel.filter((e) => e.u === u && e.v === v);
  /** The head of the branch with the staged edits, and the places of those that cannot be applied. */
  const applied = () => {
    let at = twin.heads[twin.branch];
    const out = [];
    twin.staged.forEach(({ u, v, key, change }, i) => {
      const edit = change(between(at, u, v).find((e) => e.key === key));
      if (edit) at = engine.commit(at.snapshot, [{ u, v, key, ...edit }]);
      else out.push(i);
    });
    return { at, out };
  };
  const without = (attrs, name) => Object.fromEntries(Object.entries(attrs).filter(([k]) => k !== name));
  const sorted = (attrs) => formatValue(Object.fromEntries(Object.entries(attrs).sort(([a], [b]) => (a < b ? -1 : 1))));
  let seed = 1;
  const next = (n) => {
    seed = (seed * 1103515245 + 12345) % 2 ** 31;
    return Math.floor((seed / 2 ** 31) * n);
  };
  const counts = {};
  let wrong = null;
  for (let step = 0; step < 400 && !wrong; step++) {
    const [u, v] = [["a", "b"], ["b", "c"]][next(2)];
    const before = applied();
    const now = between(before.at, u, v);
    const edge = now[next(now.length)];
    const [weight, name, value] = [next(6), ["fare", "seats", "x"][next(3)], ["1", "1.0", "-Infinity", '"x"'][next(4)]];
    const names = `$("#form-edge").elements.u.value = "${u}"; $("#form-edge").elements.v.value = "${v}"; $("#form-edge").elements.key.value = ""; $("#form-edge").elements.v.dispatchEvent(new Event("input", { bubbles: true }));`;
    const picked = edge && `await act.click(all("#parallel button").find((e) => e.textContent === "${edge.key}"));`;
    const attr = (button) => `await act.submit("#form-attr", "${button}", ${JSON.stringify({ key: name, value })});`;
    const edits = {
      add: () => [`await act.submit("#form-edge", "add", { key: "", weight: "${weight}", attrs: "" });`, { key: String([...Array(99).keys()].find((n) => n >= now.length && now.every((e) => e.key !== String(n)))), change: (e) => (e ? null : { op: "add_parallel_edge", weight }) }],
      remove: () => [`${picked} await act.submit("#form-edge", "remove");`, { change: (e) => e && { op: "remove_parallel_edge" } }],
      weight: () => weight !== Number(edge.weight) && [`${picked} await act.submit("#form-edge", "set", { weight: "${weight}" });`, { change: (e) => e && { op: "set_parallel_edge", weight } }],
      set: () => [picked + attr("set"), { change: (e) => e && { op: "set_parallel_edge", attrs: { ...e.attrs, [name]: parseJson(value) } } }],
      unset: () => Object.hasOwn(edge.attrs, name) && [picked + attr("remove"), { change: (e) => (e && Object.hasOwn(e.attrs, name) ? { op: "set_parallel_edge", attrs: without(e.attrs, name) } : null) }],
      // The whole map: the edit is about the one attribute that is another one now.
      attrs: () => !(Object.hasOwn(edge.attrs, name) && formatValue(edge.attrs[name]) === value) && [`${picked} await act.submit("#form-edge", "set", ${JSON.stringify({ attrs: formatValue({ ...edge.attrs, [name]: parseJson(value) }) })});`, { change: (e) => e && { op: "set_parallel_edge", attrs: { ...e.attrs, [name]: parseJson(value) } } }],
    };
    let kind = ["add", "remove", "weight", "weight", "set", "set", "unset", "attrs", "attrs", "unstage", "unstage", "commit", "commit", "revert", "merge", "checkout"][next(16)];
    // Most of what cannot be applied is taken out soon, or there would be few commits.
    const stuck = before.out.length > 0 && next(2) > 0;
    if (stuck) kind = "unstage";
    let script = "";
    const head = twin.heads[twin.branch];
    if (kind in edits) {
      const made = kind === "add" || edge ? edits[kind]() : null;
      if (!made) continue;
      script = made[0];
      twin.staged.push({ u, v, key: edge?.key, ...made[1] });
    } else if (kind === "unstage") {
      if (!twin.staged.length) continue;
      const i = stuck ? before.out[next(before.out.length)] : next(twin.staged.length);
      script = `await act.click(all("#pending button")[${i}]);`;
      twin.staged.splice(i, 1);
    } else if (kind === "commit") {
      script = "await act.commit();";
      const { at, out } = applied();
      if (out.length) kind = "refusal";
      else {
        // One version for all of them, as on the page.
        twin.heads[twin.branch] = engine.call("apply_diff", { snapshot: head.snapshot, diff: engine.diff(head.snapshot, at.snapshot) });
        twin.staged = [];
      }
    } else if (kind === "revert") {
      if (!head.parent) continue;
      script = `await act.click($("#revert"));`;
      twin.heads[twin.branch] = engine.call("revert", { snapshot: head.snapshot, version: head.version });
    } else if (kind === "checkout") {
      twin.branch = twin.branch === "main" ? "other" : "main";
      script = `$("#branch").value = "${twin.branch}"; $("#branch").dispatchEvent(new Event("change")); await act.idle();`;
    } else {
      const from = twin.branch === "main" ? "other" : "main";
      script = `$("#merge-from").value = "${from}"; await act.click($("#merge"));`;
      try {
        twin.heads[twin.branch] = engine.merge(head.snapshot, twin.heads[from].snapshot);
      } catch (e) {
        if (e.name !== "MergeConflictError") throw e;
        kind = "conflict";
      }
    }
    counts[kind] = (counts[kind] ?? 0) + 1;
    const { at, out } = applied();
    if (out.length) counts.marked = (counts.marked ?? 0) + 1;
    const expected = between(at, u, v).map((e) => `${e.key} ${e.weight} ${sorted(e.attrs)}`).sort();
    const shown = await evaluate(`(async () => { ${names} ${script} ${names} return { edges: all("#parallel li").map((e) => e.textContent), staged: $("#pending").children.length, marked: all("#pending li").map((e, i) => (e.className === "failed" ? i : -1)).filter((i) => i >= 0), status: $("#status").textContent, forms: all("#parallel button").map((e) => { e.click(); const f = $("#form-edge").elements; return [f.key.value, f.weight.value, f.attrs.value].join(" "); }) }; })()`);
    const plain = (texts) => texts.map((line) => line.replace(/\{.*/, (attrs) => sorted(parseJson(attrs)))).sort();
    const right = same(plain(shown.edges), expected) && same(plain(shown.forms), expected) && shown.staged === twin.staged.length && same(shown.marked, out);
    const file = right && ["commit", "refusal", "revert", "merge"].includes(kind) ? (await saved()).parallel : null;
    const { parallel } = engine.call("content", { snapshot: twin.heads[twin.branch].snapshot, typed: true });
    if (!right || (file && formatValue(file) !== formatValue(parallel))) wrong = { step, kind, script, expected, out, shown, file: file && formatValue(file), engine: formatValue(parallel) };
  }
  check("staging, unstaging, commits, reverts, merges and checkouts in any order agree with the engine", !wrong && ["add", "remove", "weight", "set", "unset", "attrs", "unstage", "commit", "refusal", "revert", "merge", "conflict", "checkout", "marked"].every((kind) => counts[kind] >= 3), JSON.stringify(wrong ?? counts));
}

/** While a file is read the user goes on with the graph at hand: whatever they do to it, to its
 * branches or to the staged edits is work that the file must not replace, and so is what they do with
 * a form, whether or not its fields can be read. Looking around is not. */
async function goingOn({ evaluate, check }) {
  const during = (before, does) => evaluate(`(async () => {
    await act.sample("rail");
    ${before}
    const staged = () => all("#pending li").map((e) => e.firstChild.textContent).join();
    const now = () => JSON.stringify([$("#view-title").textContent, all("#canvas .node").length, staged(), all("form input").map((e) => (e.type === "radio" ? e.checked : e.value))]);
    const file = await act.slow("late.cgs");
    ${does}
    const then = now();
    await file.finish();
    const out = [$("#status").textContent.replace(/^late\\.cgs was not opened.*$/, "kept").replace(/^Opened late\\.cgs.*$/, "opened"), now() === then, staged()];
    for (const form of all("form")) form.reset();
    return out;
  })()`);
  const two = `for (const node of ["one", "two"]) await act.submit("#form-node", "add", { node, attrs: "" });`;
  const wrong = `await act.submit("#form-node", "remove", { node: "nowhere" });`;
  const both = "+ node one,+ node two";
  for (const [what, before, does, left] of [
    ["one of two staged edits is unstaged", two, `await act.click($("#pending button"));`, "+ node two"],
    ["all of them are discarded", two, `await act.click($("#form-commit [name=discard]"));`, ""],
    ["a commit is refused", wrong, `await act.commit();`, "− node nowhere"],
    ["an edit is refused", `await act.sample("timetable"); ${two}`, `await act.submit("#form-edge", "remove", { u: "Tokyo", v: "Osaka", key: "ship" });`, both],
    ["a branch is made", two, `await act.submit("#form-branch", "", { name: "side" });`, both],
    ["a branch is merged", "", `await act.click($("#merge"));`, ""],
    ["a commit is reverted", "", `await act.click($("#revert"));`, ""],
    ["a word of the message is written", two, `const { message } = $("#form-commit").elements; message.value = "my"; message.dispatchEvent(new Event("input", { bubbles: true }));`, both],
    // The page refuses the first ones before it stages or commits anything, and the browser those without
    // a name. All was written before the file was chosen, so what counts is the button.
    ...[
      ["a timestamp that is no integer", "#form-commit", "commit", { message: "mine", timestamp: "1.25" }],
      ["a weight below zero", "#form-edge", "set", { u: "Tokyo", v: "Omiya", weight: "-1" }],
      ["attributes that are no JSON", "#form-node", "add", { node: "three", attrs: "[" }],
      ["a value that is no JSON", "#form-attr", "set", { kind: "node", node: "Tokyo", key: "kind", value: "hub" }],
      ["half a JSON string for an ID", "#form-node", "remove", { node: '"Tokyo' }],
      ["no ID for a node", "#form-node", "add", { node: "" }],
      ["no name for a branch", "#form-branch", "", {}],
    ].map(([what, form, button, values]) => [`${what} is sent`, `${two} await act.submit("${form}", "${button}", ${JSON.stringify(values)});`, `await act.submit("${form}", "${button}");`, both]),
  ]) {
    const got = await during(before, does);
    check(`a file being read replaces nothing after ${what}`, same(got, ["kept", true, left]), JSON.stringify(got));
  }
  const looked = await during(two, `await act.query("MATCH (n) RETURN n"); await act.click($("#run-algorithm")); await act.click($("#build-index")); await act.click($("#relayout")); $("#branch").value = "maglev"; $("#branch").dispatchEvent(new Event("change")); await act.idle(); all("#graph-log .commit").at(-1).dispatchEvent(new MouseEvent("click")); await act.idle(); $("#form-commit [name=discard]").focus();`);
  const idle = await during("", `await act.click($("#form-commit [name=discard]"));`);
  check("but it is opened after a look around, or if there was nothing to discard", same([looked, idle], [["opened", false, ""], ["opened", false, ""]]), JSON.stringify([looked, idle]));
}

/** New nodes appear where the user looks, however small the canvas is and whatever it showed before. */
async function places({ evaluate, check, emulate, mouse, key }) {
  /** What is drawn: how many dots are inside the canvas, the boxes of the dots and of the names, the view. */
  const look = () => evaluate(`(() => {
    const c = $("#canvas").getBoundingClientRect();
    const box = (e) => { const b = e.getBoundingClientRect(); return [b.left - c.left, b.top - c.top, b.right - c.left, b.bottom - c.top].map(Math.round); };
    const nodes = all("#world .node");
    const dots = nodes.map((n) => box(n.querySelector(".dot")));
    return { nodes: nodes.length, inside: dots.filter(([l, t, r, b]) => l >= 0 && t >= 0 && r <= c.width && b <= c.height).length, dots, names: nodes.map((n) => box(n.querySelector("text"))), size: [c.width, c.height].map(Math.round), view: $("#world").getAttribute("transform") };
  })()`);
  const add = (node) => evaluate(`act.submit("#form-node", "add", { node: "${node}", attrs: "" })`);
  const shows = ({ nodes, inside }, n) => nodes === n && inside === n;
  await emulate({ size: [320, 480] });
  for (const [label, before] of [["on an empty canvas", ""], ["after a graph that was zoomed in", `await act.sample("rail"); for (let i = 0; i < 6; i++) $("#zoom-in").click();`]]) {
    await evaluate(before);
    await evaluate(`act.sample("empty")`);
    await add("only");
    const staged = await look();
    await evaluate("act.commit()");
    const committed = await look();
    check(`the first node is visible at once and stays where it is, ${label}`, shows(staged, 1) && same(staged, committed), JSON.stringify([staged, committed]));
  }
  for (const node of ["two", "three", "four", "five"]) await add(node);
  const five = await look();
  const apart = ([a, b, c, d], [e, f, g, i]) => c <= e || g <= a || d <= f || i <= b;
  const boxes = [...five.dots, ...five.names];
  check("the next ones are beside it, none on another or on its name", shows(five, 5) && boxes.every((b, i) => boxes.every((c, j) => i === j || apart(b, c))), JSON.stringify(five));

  await emulate({ size: [1440, 900] });
  await evaluate(`await act.sample("rail"); for (let i = 0; i < 4; i++) $("#zoom-in").click()`);
  const zoomed = await look();
  await add("new");
  const beside = await look();
  check("a new node does not take the user's view away", zoomed.inside < zoomed.nodes && beside.view === zoomed.view && beside.inside === zoomed.inside + 1, JSON.stringify([zoomed.view, beside.view, zoomed.inside, beside.inside]));
  const [x, y] = await evaluate(`(() => { const c = $("#canvas").getBoundingClientRect(); return [c.left + 25, c.top + 25]; })()`);
  await mouse("mousePressed", x, y, { clickCount: 1 });
  await mouse("mouseReleased", x, y, { clickCount: 1 });
  await mouse("mousePressed", x, y, { clickCount: 2 });
  await mouse("mouseReleased", x, y, { clickCount: 2 });
  const clicked = await look();
  const [l, t, r, b] = clicked.dots.at(-1);
  check("a double-click puts one where it was", clicked.nodes === beside.nodes + 1 && clicked.view === beside.view && Math.hypot((l + r) / 2 - 25, (t + b) / 2 - 25) < 3, JSON.stringify([clicked.dots.at(-1), clicked.view]));

  // A graph that an algorithm builds has places and a view of its own.
  const press = (text) => evaluate(`all("#algorithm-result button, #banner button").find((b) => b.textContent === "${text}").click()`);
  const derive = async () => {
    await evaluate(`$("#algorithm").value = "subgraph"; $("#algorithm-args").value = '{"nodes": ["0", "1", "2"]}'; $("#run-algorithm").click()`);
    await press("View it");
  };
  await evaluate(`act.sample("scalefree")`);
  const home = await look();
  await derive();
  const derived = await look();
  await press("Back to branch head");
  const back = await look();
  check("the graph is where it was after a look at one that is derived from it", shows(home, 80) && shows(derived, 3) && same(home, back), JSON.stringify([derived.view, home.view, back.view, back.inside]));
  await derive();
  await add("staged");
  await press("Back to branch head");
  const staged = await look();
  check("so is a node that was staged meanwhile, in the middle", shows(staged, 81) && same(staged.dots.slice(0, 80), home.dots), JSON.stringify([staged.view, staged.dots.at(-1)]));
  await evaluate(`$("#form-commit [name=discard]").click()`);
  await derive();
  await press("Start a branch from it");
  check("a branch that starts from the derived graph looks like it", same(await look(), derived), JSON.stringify([derived, await look()]));

  // A layout moves the nodes for half a second. What happens meanwhile comes later.
  await evaluate(`act.sample("rail")`);
  const moving = await evaluate(`(async () => {
    const canvas = $("#canvas");
    const wait = (ms) => new Promise((r) => setTimeout(r, ms));
    const node = (id) => all("#canvas .node").find((n) => n.dataset.id === id);
    const where = () => all("#canvas .node").map((n) => n.getAttribute("transform").replace(/\\d+\\.\\d+/g, (x) => Math.round(x)));
    const view = () => $("#world").getAttribute("transform");
    const settled = async () => {
      await act.idle();
      for (let before, now = ""; before !== now; now = JSON.stringify([where(), view()])) {
        before = now;
        for (let i = 0; i < 5; i++) await new Promise(requestAnimationFrame);
        await wait(50);
      }
    };
    const circle = async () => { $("#algorithm").value = "circular_layout"; $("#algorithm-args").value = "{}"; await act.click($("#run-algorithm")); };
    await circle(); await settled();
    const round = where();
    await act.click($("#relayout")); await settled();
    const calm = [where(), view()];
    await circle(); await act.click($("#relayout")); await settled();
    const last = [where(), view()];

    await circle(); await settled();
    await act.click($("#relayout")); await wait(150);
    canvas.setPointerCapture = () => {}; // which there is only for a real pointer
    const dot = node("Tokyo").querySelector(".dot").getBoundingClientRect();
    const fire = (type, on, d) => on.dispatchEvent(new PointerEvent(type, { bubbles: true, pointerId: 1, clientX: dot.left + d, clientY: dot.top + d }));
    fire("pointerdown", node("Tokyo").querySelector(".dot"), 0); fire("pointermove", canvas, 70); fire("pointerup", canvas, 70);
    delete canvas.setPointerCapture;
    const dropped = node("Tokyo").getAttribute("transform");
    await settled();
    const dragged = [node("Tokyo").getAttribute("transform") === dropped, where().filter((p, i) => p !== calm[0][i]).length];

    await circle(); await settled();
    await act.click($("#relayout")); await wait(150);
    $("#zoom-in").click();
    const zoomed = view();
    await settled();
    const kept = view() === zoomed;

    await circle(); await settled();
    await act.click($("#relayout")); await wait(100);
    $("#zoom-in").click(); $("#fit").click();
    await settled();
    return { moved: round.filter((p, i) => p !== calm[0][i]).length, last: JSON.stringify(last) === JSON.stringify(calm), dragged, zoomed: kept, fitted: JSON.stringify([where(), view()]) === JSON.stringify(calm) };
  })()`);
  check("a node that is dragged and a view that is zoomed while a layout moves the nodes stay, and the last of two layouts wins", moving.moved > 20 && moving.last && same(moving.dragged, [true, 1]) && moving.zoomed && moving.fitted, JSON.stringify(moving));
  await emulate({ size: [1440, 900], features: { "prefers-reduced-motion": "reduce" } });
  const jumps = await evaluate(`(async () => {
    const where = () => JSON.stringify(all("#canvas .node").map((n) => n.getAttribute("transform")));
    const out = [];
    for (const button of ["#run-algorithm", "#relayout"]) {
      const before = where();
      await act.click($(button));
      const at = where();
      await new Promise((r) => setTimeout(r, 700));
      out.push([at !== before, where() === at]);
    }
    return out;
  })()`);
  check("who wants less motion sees the nodes in their new places at once", same(jumps, [[true, true], [true, true]]), JSON.stringify(jumps));
  for (const size of [[320, 256], [320, 180], [341, 160]]) {
    await emulate({ size });
    await evaluate(`act.sample("rail")`);
    const low = await look();
    const extent = (i) => Math.max(...low.dots.map((d) => d[i + 2])) - Math.min(...low.dots.map((d) => d[i]));
    check(`the graph fills a canvas of ${low.size.join(" by ")} pixels, and is not mirrored`, shows(low, 26) && extent(1) > low.size[1] / 3 && / scale\(0\.\d+\)/.test(low.view), JSON.stringify([low.view, extent(0), extent(1)]));
  }
  const sized = async (...size) => {
    await emulate({ size });
    await evaluate(`new Promise((done) => requestAnimationFrame(() => setTimeout(done, 50)))`);
    return look();
  };
  await sized(1440, 900);
  await evaluate(`act.sample("rail")`);
  const whole = [await sized(390, 740), await sized(1440, 900)];
  await evaluate(`$("#zoom-in").click()`);
  const own = [await look(), await sized(390, 740)];
  check("a graph that is shown as a whole stays so in a window of another size, and a view of the user's own is left alone", whole.every((w) => shows(w, 26)) && whole[0].view !== whole[1].view && own[0].view === own[1].view, JSON.stringify([...whole, ...own].map(({ view, inside }) => [view, inside])));

  // Whether a view shows the whole graph is a fact about that view, wherever the user has been since.
  const run = (name, args = "{}") => evaluate(`$("#algorithm").value = "${name}"; $("#algorithm-args").value = ${JSON.stringify(args)}; $("#run-algorithm").click()`);
  const away = async () => {
    await run("line_graph"); // none of its nodes is one of the graph
    await press("View it");
  };
  const views = (list) => JSON.stringify(list.map(({ view, nodes, inside, size }) => [view, nodes, inside, size]));
  await sized(1440, 900);
  await evaluate(`act.sample("rail")`);
  const first = await look();
  await away();
  await press("Back to branch head");
  const after = [await look(), await sized(390, 740)];
  await away();
  await sized(1440, 900);
  await add("staged");
  await press("Back to branch head");
  const during = [await look(), await sized(390, 740), await sized(1440, 900)];
  await evaluate(`$("#form-commit [name=discard]").click()`);
  check("so it is after a look at a derived graph, whether the window changes its size after that or meanwhile", same(after[0], first) && shows(after[1], 26) && during.every((d) => shows(d, 27)) && same(during[0].dots.slice(0, 26), first.dots), views([first, ...after, ...during]));
  const middle = during[0].dots.at(-1);
  check("and a node that was staged meanwhile is in the middle of the view as it is now", Math.hypot((middle[0] + middle[2] - first.size[0]) / 2, (middle[1] + middle[3] - first.size[1]) / 2) < 120, JSON.stringify([middle, first.size]));
  await evaluate(`$("#zoom-in").click()`);
  const mine = await look();
  await away();
  await sized(390, 740);
  await press("Back to branch head");
  check("but a view of the user's own is the same one afterwards", (await look()).view === mine.view && !shows(await look(), 26), views([mine, await look()]));

  await sized(1440, 900);
  await evaluate(`act.sample("scalefree")`);
  await derive();
  await press("Start a branch from it");
  await evaluate(`$("#branch").value = "main"; $("#branch").dispatchEvent(new Event("change"))`);
  check("nor is a part of the graph outside after a branch that starts from the derived one", shows(await look(), 80), views([await look()]));

  // The keyboard goes through all nodes without moving a view that has them all, however low the canvas is.
  for (const size of [[1440, 900], [320, 256], [341, 160]]) {
    await sized(...size);
    await evaluate(`await act.sample("rail"); all("#canvas .node")[0].focus()`);
    const seen = [await look()];
    for (let i = 0; i < 25; i++) {
      await key("ArrowRight");
      seen.push(await look());
    }
    const last = await evaluate(`document.activeElement.dataset.id`);
    const other = await sized(390, 740);
    check(`the arrow keys leave the view of the whole graph alone in a canvas of ${seen[0].size.join(" by ")} pixels`, last === "Toyohashi" && shows(seen[0], 26) && seen.every((s) => same(s, seen[0])) && shows(other, 26), views([...seen.slice(0, 3), other]));
  }
  // A pointer trembles when it clicks; only one that goes further moves the view.
  const corner = () => evaluate(`(() => { const c = $("#canvas").getBoundingClientRect(); return [c.left + 12, c.top + 12]; })()`);
  const drag = async ([x, y], [dx, dy]) => {
    await mouse("mousePressed", x, y);
    await mouse("mouseMoved", x + dx, y + dy, { buttons: 1 });
    await mouse("mouseReleased", x + dx, y + dy);
    return look();
  };
  await sized(1440, 900);
  await evaluate(`act.sample("rail")`);
  const still = [await look(), await drag(await corner(), [1, 2])];
  await mouse("mouseWheel", ...(await corner()), { button: "none", clickCount: 0, deltaX: 40, deltaY: 0 });
  still.push(await look(), await sized(390, 740));
  await sized(1440, 900);
  const panned = [await drag(await corner(), [30, 40]), await sized(390, 740)];
  check("a click that trembles and a wheel that turns sideways move nothing, dragging the background does", same(still[0], still[1]) && same(still[0], still[2]) && shows(still[3], 26) && panned[0].view !== still[0].view && panned[0].view === panned[1].view, views([...still, ...panned]));
  // The buttons and the wheel do what they say at any scale, also where the whole graph needs less than 0.1.
  const scaleOf = ({ view }) => Number(view.match(/scale\((.*)\)/)[1]);
  const zoomBy = async (id, times) => {
    const seen = [];
    for (let i = 0; i < times; i++) {
      await evaluate(`$("#zoom-${id}").click()`);
      seen.push(await look());
    }
    return seen;
  };
  await sized(341, 160);
  await evaluate(`act.sample("scalefree")`);
  const all = await look();
  const [out] = await zoomBy("out", 1);
  await mouse("mouseWheel", ...(await corner()), { button: "none", clickCount: 0, deltaX: 0, deltaY: 200 });
  const turned = await look();
  const bigger = await sized(1440, 900);
  await sized(341, 160);
  const [into, back_out] = [(await zoomBy("in", 6)).map(scaleOf), (await zoomBy("out", 12)).map(scaleOf)];
  await sized(1440, 900);
  back_out.push(...(await zoomBy("out", 1)).map(scaleOf)); // where the whole graph would be larger
  await sized(341, 160);
  check("zooming out ends where the whole graph is shown, and never makes it larger", scaleOf(all) < 0.09 && shows(all, 80) && same(out, all) && same(turned, all) && shows(bigger, 80), views([all, out, turned, bigger]));
  check("so it does step by step from closer by", into.every((k, i) => k > (into[i - 1] ?? scaleOf(all))) && back_out.every((k, i) => k <= (back_out[i - 1] ?? into.at(-1))) && back_out.at(-1) === scaleOf(all), JSON.stringify([scaleOf(all), into, back_out]));
  await evaluate(`act.sample("rail")`);
  const least = (await zoomBy("out", 12)).map(scaleOf);
  // The whole graph fits a larger window at a larger scale, but this view is the user's own by now.
  await sized(1440, 900);
  const own_view = scaleOf((await zoomBy("out", 1))[0]);
  check("a graph that needs no less than 0.1 is not made smaller than that", least.every((k, i) => k <= (least[i - 1] ?? 1)) && least.at(-1) === 0.1 && own_view === 0.1, JSON.stringify([least, own_view]));
  await sized(1440, 900);
  await evaluate(`act.sample("rail")`);
  const [i, left, top] = await evaluate(`all("#canvas .node").map((n, i) => { const b = n.querySelector(".dot").getBoundingClientRect(); return [i, b.x + b.width / 2, b.y + b.height / 2]; }).sort((p, q) => p[1] - q[1])[0]`);
  const [edge] = await corner();
  const steps = [await look()];
  const arrive = async () => {
    await evaluate(`all("#canvas .node")[${i ? i - 1 : i + 1}].focus()`);
    await key(i ? "ArrowRight" : "ArrowLeft");
    steps.push(await look());
  };
  steps.push(await drag([left, top], [90, 0]));
  await arrive();
  steps.push(await drag([left + 90, top], [edge - 80 - left - 90, 0]));
  await arrive();
  check("a node that was dragged out of the view of the whole graph is back in it when the keyboard gets there, one that is still in it moves nothing", steps.map((s) => s.inside).join() === "26,26,26,25,26" && steps.slice(1, 4).every((s) => s.view === steps[0].view) && steps[4].view !== steps[0].view, views(steps));

  await sized(1440, 900);
  await evaluate(`act.sample("rail")`);
  const short = await evaluate(`(async () => {
    const wait = (ms) => new Promise((r) => setTimeout(r, ms));
    const state = () => JSON.stringify([$("#world").getAttribute("transform"), all("#canvas .node").map((n) => n.getAttribute("transform"))].flat().map((x) => x.replace(/\\d+\\.\\d+/g, (n) => Number(n).toFixed(1))));
    const run = async (name) => { $("#algorithm").value = name; $("#algorithm-args").value = "{}"; await act.click($("#run-algorithm")); };
    const calm = state();
    run("circular_layout"); await wait(800);
    const round = state();
    run("complement"); await act.click($("#relayout")); await wait(100);
    await act.click($("#algorithm-result button")); await wait(800);
    await act.click($("#banner button"));
    return [round !== calm, state() === calm];
  })()`);
  check("a layout that is still moving the nodes when a derived graph is viewed has come to its end afterwards", same(short, [true, true]), JSON.stringify(short));

  // A node that was staged and taken back leaves no place behind, at which the next one of its name would be hidden.
  const discard = () => evaluate(`$("#form-commit [name=discard]").click()`);
  const sweep = async () => {
    const [x, y] = await corner();
    return drag([x, y], [(await look()).size[0] - 24, 0]);
  };
  for (const [what, takeBack] of [
    ["discarded", discard],
    ["unstaged", () => evaluate(`$("#pending button").click()`)],
    ["dragged and discarded", async () => {
      await drag(await evaluate(`(() => { const b = $("#canvas .dot").getBoundingClientRect(); return [b.x + b.width / 2, b.y + b.height / 2]; })()`), [-150, 60]);
      await discard();
    }],
    ["discarded beside a derived graph", async () => {
      await away();
      await discard();
      await press("Back to branch head");
    }],
  ]) {
    await evaluate(`act.sample("empty")`);
    await add("x");
    const once = await look();
    await takeBack();
    const moved = await sweep();
    await add("x");
    const again = await look();
    await evaluate("act.commit()");
    const committed = await look();
    check(`a node that was ${what} is as good as new when it is staged again, in the middle of what the user sees by then`, shows(again, 1) && same(again.dots, once.dots) && moved.view !== once.view && again.view === moved.view && same(committed, again), JSON.stringify([once, moved.view, again, committed]));
  }
  // A name that no graph can hold is refused at once, not by the commit.
  await evaluate(`act.sample("empty")`);
  await add('\\"\\\\ud800\\"');
  const half = await evaluate(`[$("#status").textContent, $("#pending-count").textContent, all("#canvas .node").length]`);
  check("a name with half of a character is not staged", half[0].startsWith('ID: "\\ud800" has half of a character') && same(half.slice(1), ["0", 0]), JSON.stringify(half));
  const halves = await evaluate(`(async () => {
    await act.submit("#form-node", "add", { node: "bad", attrs: '{"k": "\\\\ud800"}' });
    const attrs = [$("#status").textContent, $("#pending-count").textContent];
    $("#index-source").value = '"\\\\ud800"';
    await act.click($("#build-index"));
    const source = $("#index-error").textContent;
    $("#index-source").value = "";
    return [...attrs, source, (await act.handles()).indexes];
  })()`);
  check("nor are attributes with half of a character, and no index starts from such a name", halves[0].startsWith("Attributes is not valid JSON") && halves[0].includes("half of a character") && halves[1] === "0" && halves[2].startsWith('Source node: "\\ud800" has half of a character') && halves[3] === 0, JSON.stringify(halves));
  // A node that some version has keeps its place there. What the user adds is in sight all the same.
  const place = (id) => evaluate(`all("#canvas .node").find((n) => n.dataset.id === "${id}")?.getAttribute("transform")`);
  await evaluate(`act.sample("rail")`);
  const oldest = [await place("Hakata"), await place("Tokyo")];
  await evaluate(`await act.submit("#form-node", "remove", { node: "Hakata" }); act.commit()`);
  const swept = await sweep();
  await add("Tokyo");
  const twice = await look();
  await discard();
  await add("Hakata");
  const [returned, spot] = [await look(), await place("Hakata")];
  await discard();
  await evaluate(`all("#graph-log .commit").at(-1).dispatchEvent(new MouseEvent("click"))`);
  check("a node that an older version has comes back to its place there and into sight, and one that is there already moves nothing", same([spot, await place("Hakata"), await place("Tokyo")], [oldest[0], ...oldest]) && swept.inside < 25 && twice.view === swept.view && shows(returned, 26), JSON.stringify([oldest, spot, swept.inside, twice.view === swept.view, returned.inside]));
  await evaluate(`act.sample("rail")`);
  await add("Atami|Mishima");
  await away();
  const between = await place("Atami|Mishima");
  await discard();
  check("nor does a node of the graph on display move when one of its name is taken back", between !== undefined && (await place("Atami|Mishima")) === between, JSON.stringify([between, await place("Atami|Mishima")]));
  await emulate({});
}

/** "Use selection" asks about the nodes that are selected, and about no others without a word. */
async function useSelection({ evaluate, check, key }) {
  await evaluate(`act.open("loop.cgs", [..."abc"].map((id) => ({ op: "add_node", id })).concat([["a", "a"], ["a", "b"], ["b", "a"], ["b", "c"]].map(([u, v]) => ({ op: "add_edge", u, v, weight: 1 }))))`);
  await evaluate(`act.use = async (name) => { $("#algorithm").value = name; $("#algorithm").dispatchEvent(new Event("change", { bubbles: true })); const proposed = $("#algorithm-args").value; await act.click($("#fill-args")); const { value } = $("#algorithm-args"); await act.click($("#run-algorithm")); return [proposed, value, $("#algorithm-result").innerText, $("#algorithm-error").textContent, $("#status").textContent]; }`);
  const focus = () => evaluate(`all("#canvas .node").find((n) => n.dataset.id === "a").focus()`);
  await focus();
  await key("Enter");
  const lone = await evaluate(`(await act.use("shortest_path")).slice(1, 4)`);
  await focus();
  await key("Enter", { shift: true });
  const heading = await evaluate(`$("#inspector h3").textContent`);
  const loop = await evaluate(`(await act.use("shortest_path")).slice(1, 4)`);
  check("a loop is selected as both ends of a path, one node as its start", heading === "Edge a → a" && same(lone, ['{"source": "a", "target": "c"}', '["a", "b", "c"]', ""]) && same(loop, ['{"source": "a", "target": "a"}', '["a"]', ""]), JSON.stringify([heading, lone, loop]));
  const flow = await evaluate(`act.use("maximum_flow_value")`);
  check("where two different nodes are needed the page says that it proposes one", same(flow.slice(1), ['{"source": "a", "sink": "c"}', "1", "", "maximum_flow_value needs two different nodes, so the page proposes the second one."]), JSON.stringify(flow));
  const pick = (a, b) => evaluate(`(async () => { $("#inspect-node").value = ${JSON.stringify(a)}; $("#inspect-second").value = ${JSON.stringify(b)}; $("#inspect-node").dispatchEvent(new Event("change")); await act.idle(); })()`);
  await pick("b", "a");
  const cut = await evaluate(`(await act.use("minimum_edge_cut")).slice(0, 3)`);
  check("arguments that can be left out are filled in as well when the user asks for it", same(cut, ["{}", '{"s": "b", "t": "a"}', '[["b", "a"]]']), JSON.stringify(cut));
  // One of several nodes, and the only one there is.
  await pick("b", "");
  const several = await evaluate(`act.each(["voronoi_cells", "steiner_tree"], async (name) => (await act.use(name))[1])`);
  await evaluate(`act.open("one.cgs", [{ op: "add_node", id: "a" }], { directed: false })`);
  await pick("a", "");
  const single = await evaluate(`act.each(["voronoi_cells", "steiner_tree", "shortest_path", "maximum_flow_value"], async (name) => (await act.use(name)).slice(0, 4).map((text) => text.replace(/\\s+/g, " ")))`);
  const says = await evaluate(`$("#status").textContent`);
  check("one selected node is enough where an algorithm takes any number, and as both ends in a graph that has no other", same(several, ['{"centers": ["b"]}', '{"terminals": ["b"]}']) && same(single.slice(0, 3), [
    ['{"centers": ["a"]}', '{"centers": ["a"]}', '{"cells": [["a", ["a"]]], "unreachable": []}', ""],
    ['{"terminals": ["a"]}', '{"terminals": ["a"]}', "[]", ""],
    ['{"source": "a", "target": "a"}', '{"source": "a", "target": "a"}', '["a"]', ""],
  ]), JSON.stringify([several, single]));
  check("and where two are needed the page says that there is only one", same(single[3], [...Array(2).fill('{"source": "a", "sink": "a"}'), "", "InvalidValueError: invalid argument: source and sink must differ"]) && says === "maximum_flow_value needs two different nodes, and this graph has only one.", JSON.stringify([single[3], says]));
  await evaluate(`act.open("loop.cgs", [..."abc"].map((id) => ({ op: "add_node", id })).concat([["a", "a"], ["a", "b"], ["b", "a"], ["b", "c"]].map(([u, v]) => ({ op: "add_edge", u, v, weight: 1 }))))`);
  // The selection stays when a version is viewed that lacks one of its nodes.
  await evaluate(`await act.submit("#form-node", "add", { node: "new", attrs: "" }); act.commit()`);
  await pick("new", "a");
  await evaluate(`all("#graph-log .commit").at(-1).dispatchEvent(new MouseEvent("click"))`);
  const [proposed, taken, , missing] = await evaluate(`act.use("shortest_path")`);
  check("a selected node that the version lacks is not replaced by another", same([proposed, taken, missing], ['{"source": "a", "target": "c"}', '{"source": "new", "target": "a"}', 'NodeNotFoundError: node "new" not found']), JSON.stringify([proposed, taken, missing]));
  await evaluate(`$("#clear-highlight").click()`);
  const none = await evaluate(`act.use("shortest_path")`);
  check("without a selection the page says whose arguments they are", none[1] === '{"source": "a", "target": "c"}' && none[4] === "No node is selected, so the arguments are what the page proposes.", JSON.stringify(none));
}

/** What the page proposes can be run as it stands, whatever has been run and viewed since: a graph
 * that the arguments name lives as long as they do, and nodes are those of the graph that is viewed. */
async function proposals({ evaluate, check }) {
  await evaluate(`act.choose_algorithm = (name) => { $("#algorithm").value = name; $("#algorithm").dispatchEvent(new Event("change", { bubbles: true })); return $("#algorithm-args").value; }`);
  await evaluate(`act.write_args = (text) => { $("#algorithm-args").value = text; $("#algorithm-args").dispatchEvent(new Event("input", { bubbles: true })); }`);
  await evaluate(`act.answer = async () => { await act.click($("#run-algorithm")); return $("#algorithm-error").textContent.split(":")[0] || $("#algorithm-result").textContent.replace(/\\s+/g, " "); }`);
  await evaluate(`act.go = (text) => act.click(all("#algorithm-result button, #banner button").find((b) => b.textContent === text))`);
  await evaluate(`act.derive = async (name) => { act.choose_algorithm(name); await act.answer(); await act.go("View it"); }`);
  /** Runs the steps on the first sample; every number is that of the graphs beside its five versions. */
  const steps = (body) => evaluate(`(async () => { await act.sample("rail"); const { snapshots } = await act.handles(); const more = async () => (await act.handles()).snapshots - snapshots; ${body} })()`);

  const compared = await steps(`
    await act.derive("complement");
    const args = act.choose_algorithm("is_isomorphic");
    const says = $("#status").textContent;
    await act.go("Back to branch head");
    const out = [says, $("#algorithm-args").value === args, await act.answer(), await act.answer(), await more()];
    act.choose_algorithm("pagerank");
    return [...out, await more()];
  `);
  check("a graph that the proposed arguments name is there for every run, until they name another", same(compared, ["The arguments name the graph that you view now. View another one and run is_isomorphic there to compare the two.", true, "false", "false", 1, 0]), JSON.stringify(compared));
  const itself = await steps(`
    await act.derive("complement");
    act.choose_algorithm("is_isomorphic");
    const out = [await act.answer(), await more()];
    await act.go("Back to branch head");
    return [...out, await act.answer(), await more()];
  `);
  check("also if the panel shows another answer when the user goes on", same(itself, ["true", 1, "false", 1]), JSON.stringify(itself));
  const edited = await steps(`
    await act.derive("complement");
    const args = act.choose_algorithm("is_isomorphic");
    await act.go("Back to branch head");
    act.write_args(args.replace("}", ', "weighted": true,}'));
    const out = [await act.answer(), await more()];
    act.write_args(args.replace("}", ', "weighted": true}'));
    out.push(await act.answer(), await act.answer(), await more());
    act.write_args('{"other": 0}');
    return [...out, await act.answer(), await more()];
  `);
  check("and if the user adds to them, with a slip on the way", same(edited, ["Arguments is not valid JSON", 1, "false", "false", 1, "HandleError", 0]), JSON.stringify(edited));
  const replaced = await steps(`
    const home = act.choose_algorithm("is_isomorphic");
    await act.derive("complement");
    const args = act.choose_algorithm("is_isomorphic");
    await act.answer();
    await act.go("Back to branch head");
    const out = [args !== home];
    for (const text of [args.replace("}", ""), args, home]) {
      act.write_args(text);
      $("#algorithm-args").dispatchEvent(new Event("change", { bubbles: true }));
      out.push(await more());
    }
    return [...out, await act.answer(), await more()];
  `);
  check("or if the user writes another one there", same(replaced, [true, 1, 1, 0, "true", 0]), JSON.stringify(replaced));
  const many = await steps(`
    const counts = [];
    for (let i = 0; i < 4; i++) {
      await act.derive("complement");
      await act.derive("line_graph");
      act.choose_algorithm("is_isomorphic");
      await act.go("Back to branch head");
      await act.answer();
      counts.push(await more());
    }
    await act.derive("complement");
    await act.go("Start a branch from it");
    act.choose_algorithm("is_isomorphic");
    $("#branch").value = "main"; $("#branch").dispatchEvent(new Event("change")); await act.idle();
    return [...counts, await act.answer(), act.choose_algorithm("pagerank"), await more()];
  `);
  check("nothing piles up, and a graph that has become a branch stays", same(many, [1, 1, 1, 1, "false", "{}", 1]), JSON.stringify(many));

  await evaluate(`act.view = (i) => { all("#graph-log .commit").at(i).dispatchEvent(new MouseEvent("click")); return act.idle(); }`);
  const offered = await steps(`
    act.choose_algorithm("complement");
    await act.answer();
    act.choose_algorithm("is_isomorphic");
    await act.view(-1);
    await act.view(0);
    const out = [await more()];
    await act.go("View it");
    return [...out, $("#view-title").textContent.split(" ")[1], await more()];
  `);
  check("the graph that the panel offers can be viewed until its next run", same(offered, [1, "complement", 1]), JSON.stringify(offered));

  // Nodes of another graph would be missing in the one that is viewed.
  const ends = (source, target) => `{"source": "${source}", "target": "${target}"}`;
  const renewed = await steps(`
    await act.derive("line_graph");
    const out = [act.choose_algorithm("shortest_path"), (await act.answer()).startsWith('[ "Atami|Mishima", ')];
    await act.go("Back to branch head");
    out.push($("#algorithm-args").value, (await act.answer()).startsWith('["Atami", '));
    act.choose_algorithm("modularity");
    out.push(await act.answer());
    await act.view(-1);
    out.push(await act.answer());
    await act.view(0);
    return out;
  `);
  check("proposed nodes are those of the graph that is viewed", same(renewed, [ends("Atami|Mishima", "Shinagawa|Tokyo"), true, ends("Atami", "Toyohashi"), true, "0", "0"]), JSON.stringify(renewed));
  const looked = await steps(`
    const args = () => $("#algorithm-args").value;
    const look = async () => { const out = [args()]; await act.view(-1); out.push(args()); await act.view(0); return [...out, args()]; };
    const pick = async (a, b) => { $("#inspect-node").value = a; $("#inspect-second").value = b; $("#inspect-node").dispatchEvent(new Event("change")); await act.idle(); };
    await pick("Kanazawa", "Tokyo");
    act.choose_algorithm("shortest_path");
    await act.answer();
    await pick("Omiya", "Tokyo");
    const out = [await look(), $("#algorithm-result .pg-stale-note") === null];
    await pick("Kanazawa", "Tokyo");
    await act.click($("#fill-args"));
    out.push(await look());
    act.write_args('{"source": "Kanazawa"}');
    out.push(await look());
    await act.click($("#clear-highlight"));
    return out;
  `);
  const next = await steps(`
    act.choose_algorithm("is_isomorphic");
    await act.sample("karate");
    const out = [await act.answer()];
    await act.sample("rail");
    $("#inspect-node").value = "Tokyo"; $("#inspect-node").dispatchEvent(new Event("change")); await act.idle();
    act.choose_algorithm("shortest_path");
    await act.click($("#fill-args"));
    await act.sample("karate");
    return [...out, $("#algorithm-args").value];
  `);
  check("another graph has proposals of its own", same(next, ["true", ends("0", "9")]), JSON.stringify(next));
  check("a look at a version without them changes neither the question for good nor what the user has asked for", same(looked, [[ends("Kanazawa", "Tokyo"), ends("Atami", "Toyohashi"), ends("Kanazawa", "Tokyo")], true, Array(3).fill(ends("Kanazawa", "Tokyo")), Array(3).fill('{"source": "Kanazawa"}')]), JSON.stringify(looked));
}

/** Marks belong to a run or to the live index, and to one version. What is cleared stays away. */
async function marks({ evaluate, check }) {
  await evaluate(`await act.sample("rail"); $("#tab-index").click()`);
  await evaluate(`act.marks = () => [$("#legend").textContent.replace(/(\\(index\\)|^shortest_path).*/, "$1"), all("#canvas .edge.marked, #canvas .edge.path, #canvas .node .value").length > 0]`);
  await evaluate(`act.look = (which) => { const rows = all("#graph-log .commit"); const row = which === "head" ? rows.find((r) => r.getAttribute("aria-label").includes("head of main")) : rows.at(-1); row.dispatchEvent(new MouseEvent("click")); return act.idle(); }`);
  const nothing = ["Marks from queries, algorithms, diffs and indexes appear here.", false];
  const ofIndex = ["distance from Tokyo (index)", true];
  const cleared = await evaluate(`(async () => {
    $("#index-source").value = "Tokyo"; await act.click($("#build-index"));
    const steps = [act.marks()];
    await act.click($("#clear-highlight"));
    steps.push(act.marks());
    await act.look("oldest"); await act.look("head");
    steps.push(act.marks());
    await act.submit("#form-node", "add", { node: "Haneda", attrs: "" });
    steps.push(act.marks()[1], (await act.handles()).indexes, $("#index-state").textContent.replace(/, at .*/, ""));
    await act.commit();
    steps.push(act.marks(), $("#index-log").children.length);
    return steps;
  })()`);
  check("marks of the live index that are cleared stay away until it follows a commit", same(cleared, [ofIndex, nothing, nothing, false, 1, "Following “main”: shortest paths from Tokyo", ofIndex, 2]), JSON.stringify(cleared));
  const both = await evaluate(`(async () => {
    const steps = [];
    await act.look("oldest");
    $("#algorithm").value = "shortest_path"; $("#algorithm-args").value = '{"source": "Tokyo", "target": "Nagoya"}'; await act.click($("#run-algorithm"));
    steps.push(act.marks());
    await act.look("head"); steps.push(act.marks());
    await act.look("oldest"); steps.push(act.marks());
    await act.click($("#clear-highlight")); steps.push(act.marks());
    await act.look("head"); steps.push(act.marks());
    await act.click($("#drop-index"));
    return steps;
  })()`);
  check("a look at the version of the index leaves the marks of a run on another one alone", same(both, [["shortest_path", true], ofIndex, ["shortest_path", true], nothing, nothing]), JSON.stringify(both));
  const layout = await evaluate(`(async () => { $("#algorithm").value = "circular_layout"; $("#algorithm-args").value = "{}"; await act.click($("#run-algorithm")); const says = $("#legend").textContent; await new Promise((r) => setTimeout(r, 700)); await act.click($("#relayout")); await new Promise((r) => setTimeout(r, 700)); return [says, $("#legend").textContent]; })()`);
  check("the legend names a layout only as long as the canvas has it", same(layout, ["circular_layout applied to the canvas", nothing[0]]), JSON.stringify(layout));
  await evaluate(`$("#tab-edit").click()`);
}

/** What the panels show belongs to the last run, to what the fields ask for and to the graph at hand,
 * or it says what it belongs to. */
async function answers({ evaluate, check }) {
  await evaluate(`act.path = () => act.open("path.cgs", [..."abc"].map((id) => ({ op: "add_node", id })).concat([["a", "b"], ["b", "c"]].map(([u, v]) => ({ op: "add_edge", u, v, weight: 1 }))))`);
  await evaluate(`act.shown = (tool) => {
    const [panel, error, time] = ["result", "error", "time"].map((part) => $("#" + tool + "-" + part));
    const text = (e) => (e && !e.hidden ? e.textContent : "").replace(/[\\d.]+ ms/, "N ms");
    const note = panel.querySelector(".pg-stale-note")?.textContent ?? "";
    return { result: panel.textContent.slice(note.length).replace(/[\\d.]+ ms/, "N ms"), note, error: text(error).split(":")[0], time: text(time), marks: all("#canvas .marked, #canvas .path").length };
  }`);
  await evaluate(`act.write = (id, text) => { $(id).value = text; $(id).dispatchEvent(new Event("input", { bubbles: true })); }`);
  await evaluate(`act.ask = async (query, params = "{}") => { act.write("#query-text", query); act.write("#query-params", params); await act.click($("#run-query")); return act.shown("query"); }`);
  await evaluate(`act.run = async (name, args) => { if ($("#algorithm").value !== name) { $("#algorithm").value = name; $("#algorithm").dispatchEvent(new Event("change", { bubbles: true })); } if (args) act.write("#algorithm-args", args); await act.click($("#run-algorithm")); return act.shown("algorithm"); }`);
  const nothing = { result: "", note: "", error: "", time: "", marks: 0 };
  const rows = 'MATCH (n) WHERE id(n) = "a" RETURN id(n) AS x';
  const good = { ...nothing, result: "1 row(s) in N msxa", marks: 1 };
  const queries = await evaluate(`act.path().then(async () => [await act.ask(${JSON.stringify(rows)}), await act.ask("bad query"), await act.ask(${JSON.stringify(rows)}), await act.ask("RETURN 1", "{oops")])`);
  check("a query that fails leaves nothing of the answer before it", same(queries, [good, { ...nothing, error: "QuerySyntaxError" }, good, { ...nothing, error: "Parameters is not valid JSON" }]), JSON.stringify(queries));
  const found = { ...nothing, result: '["a", "b", "c"]', time: "N ms", marks: 5 };
  const runs = await evaluate(`[await act.run("shortest_path", '{"source": "a", "target": "c"}'), await act.run("shortest_path", '{"source": "a", "target": "absent"}'), await act.run("shortest_path", '{"source": "a", "target": "c"}'), await act.run("shortest_path", '{"source": ')]`);
  check("nor does an algorithm that fails", same(runs, [found, { ...nothing, error: "NodeNotFoundError" }, found, { ...nothing, error: "Arguments is not valid JSON" }]), JSON.stringify(runs));
  const switched = await evaluate(`(async () => { await act.ask("bad query"); await act.run("shortest_path", '{"source": "a", "target": "absent"}'); $("#index-source").value = "absent"; await act.click($("#build-index")); await act.sample("rail"); return [act.shown("query"), act.shown("algorithm"), $("#index-error").textContent]; })()`);
  check("another graph starts without the errors of the one before", same(switched, [nothing, nothing, ""]), JSON.stringify(switched));

  // In the rows a node is a text like any other.
  const told = await evaluate(`act.open("texts.cgs", [{ op: "add_node", id: "hub" }, { op: "add_node", id: "x", attrs: { kind: "hub", pair: ["x", "hub"] } }, { op: "add_edge", u: "x", v: "hub", weight: 1 }]).then(async () => {
    const marked = async (what) => { await act.ask("MATCH (n {kind: 'hub'})-[r]-(m) RETURN " + what); return all("#canvas .marked").map((e) => e.dataset.id ?? e.dataset.edge).sort().join(" "); };
    return act.each(["n.kind, n.pair", "n.kind, id(n)", "r, n.pair", "collect(n), m"], marked);
  })`);
  check("a query marks what it returns, and nothing that is only called like a text in the rows", same(told, ["", "x", '["x","hub"]', "hub x"]), JSON.stringify(told));
  const examples = await evaluate(`(async () => {
    await act.sample("rail");
    const ids = new Set(all("#canvas .node").map((e) => e.dataset.id));
    return act.each(all("#query-examples option"), async ({ value }) => {
      $("#query-examples").value = value;
      $("#query-examples").dispatchEvent(new Event("change"));
      await act.click($("#run-query"));
      const named = new Set(all("#query-result td").map((e) => e.textContent).filter((id) => ids.has(id)));
      return [named.size, all("#canvas .marked").filter((e) => named.has(e.dataset.id)).length, all("#canvas .marked").length];
    });
  })()`);
  check("the examples mark every node that they return", examples.filter(([named]) => named > 0).length > 3 && examples.every(([named, ...marked]) => marked.every((n) => n === named)), JSON.stringify(examples));

  // What the fields ask for can change after the run.
  await evaluate(`act.path()`);
  const asked = await evaluate(`(async () => {
    await act.ask(${JSON.stringify(rows)}, '{"p": 1}');
    act.write("#query-text", ${JSON.stringify(rows.replace('"a"', '"b"'))});
    const steps = [act.shown("query").note];
    act.write("#query-text", ${JSON.stringify(rows)});
    steps.push(act.shown("query").note);
    await act.run("shortest_path", '{"source": "a", "target": "c"}');
    $("#algorithm").value = "pagerank"; $("#algorithm").dispatchEvent(new Event("change", { bubbles: true }));
    const { note, time, result } = act.shown("algorithm");
    steps.push(note, time, result);
    $("#algorithm").value = "shortest_path"; $("#algorithm").dispatchEvent(new Event("change", { bubbles: true }));
    act.write("#algorithm-args", '{"source": "a", "target": "c"}');
    steps.push(act.shown("algorithm").note, act.shown("algorithm").time);
    return steps;
  })()`);
  check("an answer says what it answers as soon as the fields ask for something else", same(asked, [`This is the answer to ${rows} with {"p": 1}. `, "", 'This is the answer to shortest_path {"source": "a", "target": "c"}. ', "", '["a", "b", "c"]', "", "N ms"]), JSON.stringify(asked));
  const later = await evaluate(`(async () => {
    const steps = [];
    await act.run("shortest_path", '{"source": "a", "target": "d"}'); await act.ask("bad query");
    await act.submit("#form-node", "add", { node: "d", attrs: "" }); await act.commit();
    steps.push(act.shown("algorithm").error, act.shown("query").error);
    await act.run("shortest_path", '{"source": "a", "target": "c"}');
    all("#graph-log .commit").at(-1).dispatchEvent(new MouseEvent("click")); await act.idle();
    const { note, time } = act.shown("algorithm");
    steps.push(note.replace(/v\\d+/g, "v"), time);
    await act.run("shortest_path", '{"source": "a", "target": "d"}');
    $("#algorithm").value = "pagerank"; $("#algorithm").dispatchEvent(new Event("change", { bubbles: true }));
    steps.push(act.shown("algorithm").error);
    return steps;
  })()`);
  check("an error goes with the version or the arguments that it was about", same(later, ["", "", "Computed on v:1; the canvas shows v:0, so its marks are hidden.", "", ""]), JSON.stringify(later));
  const built = await evaluate(`act.path().then(async () => {
    const steps = [];
    await act.ask(${JSON.stringify(rows)});
    await act.run("shortest_path", '{"source": "a", "target": "c"}');
    const before = (await act.handles()).snapshots;
    steps.push((await act.run("reverse", "{}")).marks, (await act.handles()).snapshots - before);
    steps.push((await act.run("shortest_path", '{"source": "a", "target": "absent"}')).marks, (await act.handles()).snapshots - before);
    await act.ask(${JSON.stringify(rows)});
    steps.push((await act.run("shortest_path", '{"source": "a", "target": "absent"}')).marks);
    return steps;
  })`);
  check("a run takes back the marks and the graph of the last one, but not the marks of a query", same(built, [0, 1, 0, 0, 1]), JSON.stringify(built));

  // What the page itself has filled in is about the graph at hand, what the user wrote stays.
  const fields = await evaluate(`(async () => {
    const args = () => $("#algorithm-args").value;
    await act.sample("rail");
    await act.run("pagerank");
    await act.run("shortest_path");
    const steps = [args()];
    await act.sample("karate");
    steps.push(args(), (await act.run("shortest_path")).error);
    act.write("#algorithm-args", '{"source": "0", "target": "5"}');
    await act.sample("grid");
    steps.push(args());
    await act.sample("rail");
    const pick = async (id) => { $("#inspect-node").value = id; $("#inspect-second").value = ""; $("#inspect-node").dispatchEvent(new Event("change")); await act.idle(); };
    $("#index-source").value = "";
    for (const id of ["Tokyo", "Kyoto"]) { await pick(id); await act.click($("#build-index")); steps.push($("#index-state").textContent.replace(/^.*?: |, at .*/g, "")); }
    await act.sample("karate");
    await act.click($("#build-index"));
    steps.push($("#index-error").textContent, $("#index-source").value);
    $("#index-source").value = "absent"; await act.click($("#build-index"));
    steps.push($("#index-error").textContent.split(":")[0]);
    await act.submit("#form-branch", "", { name: "side" });
    steps.push($("#index-error").textContent);
    await act.click($("#build-index"));
    await act.submit("#form-node", "add", { node: "absent", attrs: "" }); await act.commit();
    steps.push($("#index-error").textContent);
    $("#index-source").value = "";
    return steps;
  })()`);
  check("what the page has filled in itself is renewed with the graph", same(fields, ['{"source": "Atami", "target": "Toyohashi"}', '{"source": "0", "target": "9"}', "", '{"source": "0", "target": "5"}', "shortest paths from Tokyo", "shortest paths from Kyoto", "", "", "NodeNotFoundError", "", ""]), JSON.stringify(fields));
  const names = await evaluate(`(async () => {
    const form = { "#form-node": ["node"], "#form-edge": ["u", "v", "key"], "#form-attr": ["node", "u", "v", "parallel"] };
    const now = () => Object.entries(form).flatMap(([id, names]) => names.map((name) => $(id).elements[name].value)).join();
    const pick = async (u, v = "") => { $("#inspect-node").value = u; $("#inspect-second").value = v; $("#inspect-node").dispatchEvent(new Event("change")); await act.idle(); };
    await act.sample("timetable");
    await pick("Tokyo", "Osaka");
    await act.click(all("#parallel button").at(-1));
    const steps = [now()];
    await pick("Osaka");
    steps.push(now());
    await pick("Tokyo", "Osaka");
    $("#form-edge").elements.v.value = "Fukuoka";
    await act.sample("karate");
    steps.push(now());
    for (const id of Object.keys(form)) $(id).reset();
    return steps;
  })()`);
  check("the forms name what is selected, and nothing of an edge or a graph from before", same(names, ["Tokyo,Tokyo,Osaka,rail,Tokyo,Tokyo,Osaka,rail", "Osaka,Osaka,,,Osaka,Osaka,,", ",,Fukuoka,,,,,"]), JSON.stringify(names));
}

/** A computation that takes too long is ended, and nothing else: the history, the index, the selection and
 * the focus are as before. What was asked before the bar came waits, what is asked after it is refused. `raw`
 * does not wait for the page. */
async function stopping(raw, t, { engine, saved, idle }) {
  const { evaluate, check } = t;
  const now = (script) => raw.evaluate(script, { steps: true });
  const bar = () => now(`({ says: $("#work").hidden ? "" : $("#work-name").textContent, more: $("#work-more").textContent, focus: document.activeElement.id, busy: $("#main").getAttribute("aria-busy"), status: $("#status").textContent })`);
  const shown = (what) => raw.until(`!$("#work").hidden && $("#work-name").textContent.startsWith("${what}")`, `the bar with "${what}"`);
  // A tolerance that is never reached: more than an hour, without more and more memory.
  const choose = `$("#algorithm").value = "eigenvector_centrality"; $("#algorithm-args").value = '{"tol": 1e-300, "max_iter": 4000000000}';`;
  const endless = `${choose} $("#run-algorithm").click();`;
  const cycles = "Running eigenvector_centrality…";
  const stop = async () => {
    await shown("Running");
    await evaluate(`$("#stop").click()`);
  };
  const state = async () => [await evaluate(`[$("#view-title").textContent, $("#branch").value, all("#branch option").map((e) => e.value), all("#graph-log .commit").map((e) => [e.dataset.version, e.getAttribute("aria-label"), e.getAttribute("aria-selected")]), all('#canvas [aria-selected="true"]').map((e) => e.dataset.id), $("#inspector").textContent, all("#canvas .node .value").map((e) => e.textContent), $("#legend").textContent, $("#index-state").textContent, all("#index-log li").length, $("#pending").textContent, await act.handles()]`), await saved()];

  await evaluate(`act.sample("scalefree")`);
  await evaluate(`await act.submit("#form-branch", "", { name: "side" }); await act.submit("#form-node", "add", { node: "on the side", attrs: '{"x": 1.0}' }); await act.commit();
    $("#branch").value = "main"; $("#branch").dispatchEvent(new Event("change")); await act.idle();
    await act.submit("#form-edge", "set", { u: "0", v: "1", weight: "2.5" }); await act.commit(); await act.click($("#merge"));
    $("#index-source").value = "0"; await act.click($("#build-index"));
    await act.submit("#form-node", "add", { node: "staged", attrs: "" });
    $("#inspect-node").value = "0"; $("#inspect-second").value = "1"; $("#inspect-node").dispatchEvent(new Event("change")); await act.idle();
    $("#tab-algorithms").click(); ${choose} $("#run-algorithm").focus()`);
  const before = await state();
  await now(`act.progress = []; new MutationObserver(() => act.progress.push($("#work-progress").textContent)).observe($("#work-progress"), { childList: true, characterData: true, subtree: true })`);
  await raw.key("Enter");
  await shown("Running");
  const running = await bar();
  check("a call that takes longer than a moment says what is running, and the focus is at Stop", same(running, { says: cycles, more: "", focus: "stop", busy: "true", status: running.status }), JSON.stringify(running));
  await raw.audit("names, labels and IDs are sound while something is running");
  const refused = await now(`["#revert", "#load-sample", "#export", "#build-index", "#form-commit [name=commit]", "#merge"].map((button) => { $(button).click(); return $("#status").textContent; }).concat((() => { $("#branch").value = "side"; $("#branch").dispatchEvent(new Event("change")); return [$("#status").textContent, $("#branch").value]; })())`);
  await now(`act.choose(new File(["<http://e/a> <http://e/p> <http://e/b> ."], "now.nt"))`);
  refused.splice(-1, 0, (await bar()).status);
  const { length } = refused;
  check("what is clicked meanwhile is refused with the reason, and the control goes back", length === 9 && refused.at(-1) === "main" && refused.slice(0, -1).every((text) => /^Not done: .+\. This is still going on: Running eigenvector_centrality\. Wait for it, or stop it\.$/.test(text)) && new Set(refused).size === length, JSON.stringify(refused));
  await raw.key("Enter");
  await idle();
  const ended = await bar();
  const after = await state();
  check("Stop ends the call and nothing else: versions, branches, index, marks, selection and staged edits stay", same(before, after), JSON.stringify([before[0], after[0]]));
  check("the page says so, and the focus is where it was", ended.says === "" && ended.busy === null && ended.focus === "run-algorithm" && ended.status === "Stopped: Running eigenvector_centrality. Nothing of it is left, and the history is as it was." && (await evaluate(`$("#algorithm-result").textContent + $("#algorithm-error").textContent`)) === "", JSON.stringify(ended));
  const told = await now("act.progress");
  check("the restoring of the history tells how far it is", told.some((text) => /^[1-9]\d* of \d+$/.test(text)), JSON.stringify(told));
  const [version] = before[0][3][0];
  const went = await evaluate(`await act.commit(); const status = $("#status").textContent; const log = $("#index-log li").textContent; await act.click($("#revert")); $("#algorithm").value = "pagerank"; $("#algorithm-args").value = "{}"; await act.click($("#run-algorithm")); [status, log, all("#graph-log .commit").map((e) => e.dataset.version), all("#algorithm-result tbody tr").length]`);
  const [lineage, number] = version.split(":");
  check("and the work goes on with the same history: the next commit, the index, a revert, a run", went[0].startsWith("Committed v" + `${lineage}:${Number(number) + 1} `) && went[1].startsWith("incremental") && went[2].length === before[0][3].length + 2 && went[3] > 0 && same(await saved(), before[1]), JSON.stringify(went));

  // Clicks before the bar comes wait for their turn, in their order.
  await evaluate(`act.sample("scalefree")`);
  await evaluate(`await act.submit("#form-node", "add", { node: "x", attrs: "" }); await act.commit(); $("#branch").focus()`);
  await now(`${endless} $("#revert").click(); $("#export").click()`);
  await shown("Running");
  const queue = await bar();
  await stop();
  const reverted = await evaluate(`[$("#view-title").textContent.startsWith("Revert"), all("#graph-log .commit").length, $("#status").textContent.slice(0, 10)]`);
  check("what is asked before that waits its turn, and whoever is in a field stays there", queue.says === cycles && queue.more === "2 more waiting." && queue.focus === "branch" && same(reverted, [true, 3, "Downloaded"]), JSON.stringify([queue, reverted]));

  // Another graph, asked for just before or while something is running.
  await now(`${endless} act.sample("karate"); 0`);
  await stop();
  const sample = await evaluate(`[$("#view-title").textContent.slice(0, 21), all("#canvas .node").length, $("#algorithm-result").textContent, $("#algorithm-error").textContent, (await act.handles()).snapshots]`);
  check("a sample waits too, and no answer of the call that was stopped comes after it", same(sample, ["Zachary's karate club", 34, "", "", 1]), JSON.stringify(sample));
  await evaluate(`await act.sample("scalefree"); act.late = await act.slow("late.cgs")`);
  await now(endless);
  await shown("Running");
  const reading = await now(`act.late.finish(); await new Promise((r) => setTimeout(r, 100)); [all("#canvas .node").length, $("#work-more").textContent]`);
  await stop();
  const opened = await evaluate(`[$("#status").textContent.slice(0, 15), all("#canvas .node").length, (await act.handles()).snapshots]`);
  check("a file that has been read while something is running is opened after it", same([reading, opened], [[80, "1 more waiting."], ["Opened late.cgs", 1, 1]]), JSON.stringify([reading, opened]));

  // A query is a call like any other, and so is an index.
  await evaluate(`await act.sample("scalefree"); $("#query-text").value = "MATCH (a), (b), (c), (d), (e) RETURN count(*)"; 0`);
  await now(`$("#run-query").click()`);
  await stop();
  const query = await evaluate(`[$("#query-result").textContent, $("#query-error").textContent, $("#status").textContent.split(".")[0], (await act.query("MATCH (n) RETURN count(*)"))[0][0]]`);
  check("a query can be stopped, and the next one answers", same(query, ["", "", "Stopped: Running the query", "80"]), JSON.stringify(query));

  // On a phone, in the dark.
  await t.emulate({ size: [320, 640], features: { "prefers-color-scheme": "dark" } });
  await now(endless);
  await shown("Running");
  const narrow = await now(`const w = $("#work").getBoundingClientRect(); const s = $("#stop").getBoundingClientRect(); [document.documentElement.scrollWidth, w.left >= 0, w.right <= 320, w.bottom <= 640, s.height >= 24, document.elementFromPoint(s.x + s.width / 2, s.y + s.height / 2) === $("#stop"), getComputedStyle($("#work")).backgroundColor !== "rgb(255, 255, 255)"]`);
  const words = await raw.broken("#work span, #work button");
  check("the bar is in sight and in reach on a phone, in the colours of the dark mode", narrow[0] <= 320 && narrow.slice(1).every(Boolean) && words.length === 0, JSON.stringify([narrow, words]));
  await stop();
  await t.emulate({});

  // Leaving the page takes the worker with it.
  await now(endless);
  await shown("Running");
  await raw.open("security.html");
  await raw.until(`!document.querySelector("#work") && document.readyState === "complete"`, "another page");
  await raw.open("playground/index.html");
  await raw.until(`Boolean(window.chronograph) && all("#canvas .node").length === 26 && !$("#main").dataset.busy`, "the page again");
  check("the page can be left while something is running, and starts anew", (await bar()).says === "" && (await evaluate(`act.handles()`)).snapshots === 5);
}

/** Documents in RDF, written by hand, become a new history, and a version is saved as each of them. What a file
 * holds is compared with the statements themselves. */
async function rdf(raw, t, { engine, idle }) {
  const { evaluate, check } = t;
  const status = () => evaluate(`$("#status").textContent`);
  const open = async (name, content) => {
    await evaluate(`act.choose(new File([${Array.isArray(content) ? `new Uint8Array(${JSON.stringify(content)})` : JSON.stringify(content)}], ${JSON.stringify(name)}))`);
    await raw.until(`!$("#status").textContent.startsWith("Reading ") && !$("#main").dataset.busy`, name);
    return status();
  };
  const statements = (data, format) => {
    const { snapshot } = engine.call("rdf_parse", { data, format });
    const { data: lines } = engine.call("rdf_serialize", { snapshot, format: "nquads" });
    engine.release([snapshot]);
    return lines.trim().split("\n").sort();
  };
  const integer = "http://www.w3.org/2001/XMLSchema#integer";
  const plain = ['<http://e/a> <http://e/name> "Zoë \\"Z\\""@en .', `<http://e/a> <http://e/age> "7"^^<${integer}> .`, "<http://e/a> <http://e/knows> <http://e/b> ."].sort();
  const named = [...plain, "<http://e/b> <http://e/knows> <http://e/a> <http://e/g> ."].sort();
  const turtle = `@prefix : <http://e/> .\n:a :name "Zoë \\"Z\\""@en ; :age 7 ; :knows :b .\n`;
  const documents = {
    ttl: ["turtle", turtle, plain],
    trig: ["trig", `${turtle}:g { :b :knows :a . }\n`, named],
    nt: ["ntriples", `${plain.join("\n")}\n`, plain],
    nq: ["nquads", `${named.join("\n")}\n`, named],
    rdf: ["rdfxml", `<rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#" xmlns="http://e/"><rdf:Description rdf:about="http://e/a"><name xml:lang="en">Zoë "Z"</name><age rdf:datatype="${integer}">7</age><knows rdf:resource="http://e/b"/></rdf:Description></rdf:RDF>`, plain],
    jsonld: ["jsonld", JSON.stringify([{ "@context": { "@vocab": "http://e/" }, "@id": "http://e/a", name: { "@value": 'Zoë "Z"', "@language": "en" }, age: 7, knows: { "@id": "http://e/b" } }, { "@id": "http://e/g", "@graph": [{ "@id": "http://e/b", "http://e/knows": { "@id": "http://e/a" } }] }]), named],
  };
  const save = (format) => evaluate(`act.saved = null; act.name = ""; $("#save-format").value = "${format}"; await act.click($("#export")); [act.saved && await act.saved.text(), act.saved?.type, act.name, $("#status").textContent]`);
  const wrong = [];
  for (const [extension, [format, text, expected]] of Object.entries(documents)) {
    // The extension counts as it does for `python -m chronograph`, in capitals too.
    for (const name of [`one.${extension}`, `TWO.${extension.toUpperCase()}`]) {
      const said = await open(name, text);
      const [data] = await save("nquads");
      const versions = await evaluate(`all("#graph-log .commit").length`);
      if (!said.startsWith(`Opened ${name}: `) || said.includes("left out") || versions !== 1 || !same(data.trim().split("\n").sort(), expected)) wrong.push([name, said, versions, data]);
    }
  }
  // RDF/XML may be UTF-16 if a byte order mark says so.
  const wide = `\ufeff<?xml version="1.0" encoding="UTF-16"?>${documents.rdf[1]}`;
  await open("wide.xml", [...wide].flatMap((c) => [c.charCodeAt(0) >> 8, c.charCodeAt(0) & 255]));
  const [data] = await save("nquads");
  if (data?.trim().split("\n").sort().join() !== plain.join()) wrong.push(["wide.xml", await status(), data]);
  check("each of the six formats is opened by its extension, with the statements that were written", wrong.length === 0, JSON.stringify(wrong));
  await open("one.ttl", turtle);
  const files = {};
  for (const [extension, [format]] of Object.entries(documents)) files[format] = [extension, ...(await save(format))];
  check("a version of RDF is saved in each of them, with the same statements", Object.entries(files).every(([format, [extension, data, , name, said]]) => same(statements(data, format), plain) && /^chronograph-v\d+-0\./.test(name) && name.endsWith(`.${extension}`) && said.startsWith("Downloaded ")) && new Set(Object.values(files).map(([, , type]) => type)).size === 6, JSON.stringify(files));

  // Mistakes in files: where they are, and nothing else happens.
  const title = await evaluate(`$("#view-title").textContent`);
  const mistakes = [
    await open("bad.ttl", "@prefix : <http://e/> .\n:a :p ; ."),
    await open("bad.xml", '<rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#">\n  <oops'),
    await open("bad.jsonld", '{\n "@id": }'),
    await open("bad.nt", [...new TextEncoder().encode('<http://e/a> <http://e/p> "ë" .\n<http://e/a> <http://e/p> "'), 0xff, 0x22, 0x20, 0x2e]),
    await open("bad.cgs", "no snapshot"),
  ];
  check("a file with a mistake is refused with its line and column, and the graph stays", mistakes[0].startsWith('Cannot open bad.ttl: RdfSyntaxError: RDF syntax error at line 2, column 7 (offset 30): expected an object, found ";"') && [1, 2].every((i) => /RdfSyntaxError: .* at line 2, column \d+/.test(mistakes[i])) && mistakes[3].includes("not valid UTF-8 at line 2, column 28 (offset 60)") && mistakes[4].includes("SnapshotFormatError") && mistakes.every((text) => text.endsWith("The previous graph is unchanged.")) && (await evaluate(`$("#view-title").textContent`)) === title && (await evaluate(`act.handles()`)).snapshots === 1, JSON.stringify(mistakes));
  const terms = Object.fromEntries([..."1234567"].map((n) => [`term${n}`, Number(n)]));
  const left = await open("dropped.jsonld", JSON.stringify({ "@id": "http://e/a", "http://e/p": "kept", ...terms }));
  check("what a document says in vain is counted, with the first places", left.includes("7 parts of the document say nothing in RDF and were left out:") && [..."12345"].every((n) => left.includes(`unmapped_property (term${n})`)) && !left.includes("term6") && left.endsWith("• and 2 more") && left.includes("• line 1, column "), left);

  // What is no RDF, or not in this format.
  await open("graphs.trig", documents.trig[1]);
  const graphs = [];
  for (const format of ["turtle", "ntriples", "rdfxml"]) graphs.push(await save(format));
  await evaluate(`act.sample("karate")`);
  const club = [];
  for (const [format] of Object.values(documents)) club.push(await save(format));
  check("a graph that is no RDF, or has named graphs where the format has none, is not saved and the page says why", [...graphs, ...club].every(([data, , , said]) => data === null && /^v\d+:0 cannot be saved as .+ \(\.\w+\)\. \w+Error: ./.test(said)) && graphs.every(([, , , said]) => said.includes("named graphs (such as <http://e/g>); write it as N-Quads or TriG")), JSON.stringify([graphs, club]));

  // The keyboard: from the sample to the file, the format and the button.
  await open("one.ttl", turtle);
  await evaluate(`act.saved = null; $("#save-format").value = "snapshot"; $("#load-sample").focus()`);
  await t.key("Tab");
  const [file] = await evaluate(`[document.activeElement.id]`);
  await t.key("Tab");
  await t.text("N-Q");
  const chosen = await evaluate(`[document.activeElement.id, document.activeElement.labels[0].textContent.startsWith("Save as"), document.activeElement.value]`);
  await t.key("Tab");
  await raw.key("Enter");
  await idle();
  const typed = await evaluate(`[document.activeElement.id, act.name, (await act.saved.text()).trim().split("\\n").sort()]`);
  check("the keyboard goes from the file to the format and saves", file === "import" && same(chosen, ["save-format", true, "nquads"]) && typed[0] === "export" && typed[1].endsWith(".nq") && same(typed[2], plain), JSON.stringify([file, chosen, typed]));
  await t.emulate({ size: [320, 740] });
  await open("dropped.jsonld", JSON.stringify({ "@id": "http://e/a", ["x".repeat(200)]: 1 }));
  const over = await evaluate(`[document.documentElement.scrollWidth, ...["#status", "#save-format", "#export", ".file-button"].map((e) => $(e).getBoundingClientRect().right <= 320)]`);
  const words = await raw.broken(".pg-toolbar label, .pg-toolbar button");
  check("all of it fits a phone", over[0] <= 320 && over.slice(1).every(Boolean) && words.length === 0, JSON.stringify([over, words]));
  await t.emulate({});
  await evaluate(`$("#save-format").value = "snapshot"; act.sample("rail")`);
}

/** The page answers after its worker: every script, key and click waits until it has done what it was asked to. */
function patient(t) {
  const evaluate = async (script) => {
    const value = await t.evaluate(script, { steps: true });
    await t.evaluate("window.act?.idle()");
    return value;
  };
  const patiently = (does) => async (...input) => {
    await does(...input);
    await t.evaluate("act.idle()");
  };
  return { ...t, evaluate, key: patiently(t.key), text: patiently(t.text), mouse: patiently(t.mouse) };
}

await browserChecks(page, async (raw) => {
  const t = patient(raw);
  const { evaluate, until, check } = t;
  const engine = await load(readFileSync(join(site, "playground", "chronograph.wasm")));
  /** The viewed version, read back from the downloaded file by another engine. */
  const saved = async () => {
    const { snapshot } = engine.call("from_bytes", { data: await evaluate("act.download()") });
    const content = engine.call("content", { snapshot, typed: true });
    engine.release([snapshot]);
    return content;
  };
  const centre = (element) => evaluate(`(() => { const e = ${element}; e.scrollIntoView({ block: "center" }); const b = e.getBoundingClientRect(); return [b.x + b.width / 2, b.y + b.height / 2]; })()`);
  const press = async (at) => {
    await t.mouse("mousePressed", ...at);
    await t.mouse("mouseReleased", ...at);
  };
  const circle = (id) => `all("#canvas .node").find((n) => n.dataset.id === ${JSON.stringify(id)}).querySelector("circle")`;
  const status = () => evaluate(`$("#status").textContent`);

  await t.before(HELPERS);
  await t.open("playground/index.html");
  await until(`Boolean(window.chronograph) && all("#canvas .node").length === 26`, "the engine and the first graph");
  check("the engine loads and draws a sample", (await status()).startsWith("Rail network"));

  // --- Every value is shown as it is.
  await evaluate(`act.open("float.cgs", [{ op: "add_node", id: "a", attrs: { pos: Infinity, neg: -Infinity, m0: -0, int: 1, nested: { list: [-Infinity, null] } } }])`);
  await evaluate(`await act.submit("#form-attr", "set", { kind: "node", node: "a", key: "one", value: "1.0" }); act.commit()`);
  const cells = await evaluate(`(await act.query("MATCH (n) RETURN n.pos, n.neg, n.m0, n.unknown, n.int, n.one, n.nested"))[0]`);
  check("query cells tell infinities, -0, 1.0 and a missing value apart", same(cells, ["Infinity", "-Infinity", "-0.0", "null", "1", "1.0", '{"list": [-Infinity, null]}']), JSON.stringify(cells));
  await press(await centre(circle("a")));
  const shown = await evaluate(`$("#inspector").textContent`);
  check("the inspector shows them too", shown.includes('{"int": 1, "m0": -0.0, "neg": -Infinity, "nested": {"list": [-Infinity, null]}, "one": 1.0, "pos": Infinity}'), shown);

  // --- IDs and keys reach the engine as they were entered: spaces, the empty key, line breaks.
  await evaluate(`act.sample("empty")`);
  await evaluate(`(async () => {
    for (const id of ["x", " x ", "y"]) await act.submit("#form-node", "add", { node: id, attrs: '{"a": 1, " a ": 2}' });
    await act.submit("#form-edge", "add", { u: " x ", v: "y", weight: "1" });
    await act.commit();
    const attr = (values) => act.submit("#form-attr", "set", values);
    await attr({ kind: "node", node: "x", key: " a ", value: "9" });
    await attr({ kind: "node", node: " x ", key: '""', value: "0" });
    await attr({ kind: "node", node: " x ", key: "  ", value: "3" });
    await attr({ kind: "edge", u: " x ", v: "y", key: " k ", value: "4" });
    await act.commit();
  })()`);
  let content = await saved();
  check("attributes go to the node and the key that were named, spaces included",
    same(content.nodes.map((n) => [n.id, n.attrs]), [[" x ", { "": 0, "  ": 3, " a ": 2, a: 1 }], ["x", { " a ": 9, a: 1 }], ["y", { " a ": 2, a: 1 }]]) && same(content.edges[0].attrs, { " k ": 4 }),
    JSON.stringify(content));
  const source = await evaluate(`(async () => { $("#index-source").value = " x "; await act.click($("#build-index")); return [$("#index-source").value, $("#legend").textContent, all("#canvas .node").filter((n) => n.querySelector(".value")).length]; })()`);
  check("the source of the index is exact, and labels show its spaces", source[0] === '" x "' && source[1].includes('distance from " x " (index)') && source[2] === 2, JSON.stringify(source));
  const quoted = await evaluate(`await act.submit("#form-node", "add", { node: '"x"@en' }), $("#status").textContent`);
  check("a quote that starts no JSON string is refused with the right form", quoted.includes(String.raw`"\"x\"@en"`), quoted);

  await evaluate(`act.open("lines.cgs", ["A\\nB", "AB", "A\\rB", "C"].map((id) => ({ op: "add_node", id })).concat([{ op: "add_edge", u: "A\\nB", v: "C", weight: 1 }, { op: "add_edge", u: "AB", v: "C", weight: 2 }, { op: "add_edge", u: "A\\rB", v: "C", weight: 3 }]))`);
  for (const id of ["A\nB", "AB", "A\rB"]) {
    await press(await centre(circle(id)));
    await evaluate(`act.submit("#form-attr", "set", { key: "picked", value: ${JSON.stringify(JSON.stringify(id))} })`);
  }
  await evaluate("act.commit()");
  content = await saved();
  check("a node picked on the canvas is the one that is edited, whatever its ID holds", same(content.nodes.map((n) => [n.id, n.attrs.picked]), [["A\nB", "A\nB"], ["A\rB", "A\rB"], ["AB", "AB"], ["C", undefined]]), JSON.stringify(content.nodes));
  await press(await centre(circle("A\nB")));
  await t.mouse("mousePressed", ...(await centre(circle("C"))), { modifiers: 8 });
  await t.mouse("mouseReleased", ...(await centre(circle("C"))), { modifiers: 8 });
  await evaluate(`act.submit("#form-edge", "set", { weight: "7" })`);
  await evaluate("act.commit()");
  content = await saved();
  check("so are the ends of an edge", same(content.edges.map((e) => [e.u, e.v, e.weight]), [["A\nB", "C", 7], ["A\rB", "C", 3], ["AB", "C", 2]]), JSON.stringify(content.edges));
  await press(await centre(circle("A\nB")));
  const heading = await evaluate(`[$("#inspector h3").textContent, $("#form-node").elements.node.value]`);
  await evaluate(`act.submit("#form-node", "remove")`);
  await evaluate("act.commit()");
  content = await saved();
  check("removing the picked node removes no other", same(content.nodes.map((n) => n.id), ["A\rB", "AB", "C"]) && same(heading, [String.raw`Node "A\nB"`, String.raw`"A\nB"`]), JSON.stringify([heading, content.nodes]));
  const pasted = await evaluate(`(() => {
    const field = $("#form-node").elements.node;
    const paste = (text) => {
      const clipboardData = new DataTransfer();
      clipboardData.setData("text/plain", text);
      return field.dispatchEvent(new ClipboardEvent("paste", { clipboardData, cancelable: true, bubbles: true }));
    };
    field.value = "";
    const plain = paste("AB");
    paste("A\\nB");
    const first = field.value;
    field.setSelectionRange(first.length - 1, first.length - 1);
    paste("\\r");
    return [plain, first, field.value];
  })()`);
  check("a pasted line break is kept instead of joining the lines", same(pasted, [true, String.raw`"A\nB"`, String.raw`"A\nB\r"`]), JSON.stringify(pasted));

  // --- Files take time to read. The last request wins, and nobody's work is replaced.
  await evaluate(`act.slow = async (name) => {
    const file = await act.file(name, [{ op: "add_node", id: name }], { message: name });
    const read = file.arrayBuffer.bind(file);
    let settle;
    file.arrayBuffer = () => new Promise((ok, fail) => { settle = { ok: async () => ok(await read()), fail }; });
    act.choose(file);
    return { finish: async () => { await settle.ok(); await new Promise((r) => setTimeout(r, 30)); await act.idle(); }, fail: async () => { settle.fail(new DOMException("cannot read", "NotReadableError")); await new Promise((r) => setTimeout(r, 30)); } };
  };
  act.state = async () => [$("#status").textContent, $("#view-title").textContent, all("#canvas .node").map((n) => n.dataset.id).join(), (await act.handles()).snapshots]`);
  const [reading, before, after] = await evaluate(`(async () => {
    const first = await act.slow("first.cgs");
    const reading = $("#status").textContent;
    await act.sample("empty");
    await act.submit("#form-node", "add", { node: "new work" });
    await act.commit();
    const before = await act.state();
    await first.finish();
    return [reading, before, await act.state()];
  })()`);
  check("a file that arrives late replaces neither a newer graph nor its commits", reading === "Reading first.cgs…" && before[2] === "new work" && before[3] === 2 && same(before, after), JSON.stringify([before, after]));
  const reversed = await evaluate(`(async () => {
    const [a, b] = [await act.slow("a.cgs"), await act.slow("b.cgs")];
    await b.finish();
    const shown = await act.state();
    await a.finish();
    return [shown, await act.state()];
  })()`);
  check("of two files the one chosen last is shown, in whatever order they arrive", reversed[0][2] === "b.cgs" && reversed[0][3] === 1 && same(reversed[0], reversed[1]), JSON.stringify(reversed));
  const failed = await evaluate(`(async () => {
    const lost = await act.slow("lost.cgs");
    await lost.fail();
    const shown = await act.state();
    const stale = await act.slow("stale.cgs");
    await act.sample("empty");
    const sample = await act.state();
    await stale.fail();
    return [shown, sample, await act.state()];
  })()`);
  check("a file that cannot be read is reported, and changes nothing", failed[0][0] === "Cannot read lost.cgs: NotReadableError: cannot read. The previous graph is unchanged." && failed[0][2] === "b.cgs", failed[0][0]);
  check("unless nobody waits for it any more", same(failed[1], failed[2]), JSON.stringify(failed));
  const edited = await evaluate(`(async () => {
    const file = await act.slow("later.cgs");
    await act.submit("#form-node", "add", { node: "kept" });
    await act.commit();
    await file.finish();
    return await act.state();
  })()`);
  check("work on the current graph while a file is read is kept, and the page says so", edited[2] === "kept" && edited[0].startsWith("later.cgs was not opened"), JSON.stringify(edited));
  await goingOn(t);

  // --- The live index goes on after a mistake in its replacement.
  await evaluate(`act.sample("rail")`);
  const index = await evaluate(`(async () => {
    const build = async (source) => { $("#index-source").value = source; await act.click($("#build-index")); };
    await build("Tokyo");
    const one = (await act.handles()).indexes;
    await build("missing");
    const error = $("#index-error").textContent;
    const state = [(await act.handles()).indexes, $("#index-state").textContent, $("#legend").textContent];
    await act.submit("#form-edge", "set", { u: "Tokyo", v: "Shinagawa", weight: "5" });
    await act.commit();
    const moved = [$("#index-log").children.length, $("#index-log li").textContent, all("#canvas .node").find((n) => n.dataset.id === "Shinagawa").querySelector(".value").textContent, $("#index-state").textContent];
    await build("Hakata");
    return { one, error, state, moved, after: (await act.handles()).indexes, followed: $("#index-state").textContent };
  })()`);
  check("a missing source leaves the index from before at work, and says so", index.one === 1 && index.state[0] === 1 && index.error.includes('"missing" not found') && index.error.includes("still active: shortest paths from Tokyo") && index.state[2].includes("distance from Tokyo (index)"), JSON.stringify(index));
  check("and it follows the next commit", index.moved[0] === 2 && index.moved[1].startsWith("incremental") && index.moved[2] === "5" && index.moved[3].endsWith("at v" + (await evaluate(`$("#view-title").textContent.match(/v(\\d+:\\d+)/)[1]`)) + "."), JSON.stringify(index.moved));
  check("a new index takes the place of the old one", index.after === 1 && index.followed.includes("shortest paths from Hakata"), index.followed);
  const kinds = await evaluate(`act.each(["shortest_paths", "components", "pagerank", "shortest_paths"], async (kind) => {
    $("#tab-index").click();
    $("#index-source").value = '"unfinished';
    $("#index-kind").value = kind;
    $("#index-kind").dispatchEvent(new Event("change", { bubbles: true }));
    const visible = ["#index-source", "#index-policy"].map((field) => $(field).offsetParent !== null);
    await act.click($("#build-index"));
    return [...visible, $("#index-error").textContent.split(":")[0], $("#index-state").textContent.replace(/^.*?: |, at .*/g, ""), (await act.handles()).indexes];
  })`);
  check("each kind of index shows and reads its own fields only", same(kinds, [
    [true, true, "Source node", "shortest paths from Hakata", 1],
    [false, true, "", "connected components", 1],
    [false, false, "", "PageRank", 1],
    [true, true, "Source node", "PageRank", 1],
  ]), JSON.stringify(kinds));
  await evaluate(`$("#index-source").value = "Hakata"; await act.click($("#build-index")); $("#tab-edit").click()`);
  const stopped = await evaluate(`(async () => { await act.submit("#form-node", "remove", { node: "Hakata" }); const text = await act.commit(); return [text, (await act.handles()).indexes, $("#index-state").textContent, $("#legend").textContent]; })()`);
  check("an index that cannot follow stops, and the page says why", stopped[0].startsWith("Committed") && stopped[0].includes("stopped: SourceMissingError") && stopped[1] === 0 && stopped[2].startsWith("No index") && !stopped[3].includes("(index)"), JSON.stringify(stopped));

  // --- The other kinds of index, each built with what the page proposes, follow a commit too.
  const newer = await evaluate(`(async () => {
    const edges = [["a", "b", 2], ["b", "c", 3], ["a", "c", 4], ["c", "d", 1]].map(([u, v, weight]) => ({ op: "add_edge", u, v, weight }));
    const nodes = ["a", "b", "c", "d"].map((id) => ({ op: "add_node", id }));
    const out = {};
    $("#index-source").value = "";
    for (const directed of [false, true]) {
      for (const kind of directed ? ["strong_components", "max_flow", "dominators"] : ["triangles", "core_numbers", "spanning_forest", "standing_query"]) {
        await act.open(kind + directed + ".cgs", [...nodes, ...edges], { directed });
        $("#tab-index").click();
        $("#index-kind").value = kind;
        $("#index-kind").dispatchEvent(new Event("change", { bubbles: true }));
        const fields = all("[data-index]").filter((label) => label.offsetParent).map((label) => label.querySelector("input, select, textarea").id.slice(6)).join(" ");
        await act.click($("#build-index"));
        const look = () => [$("#index-log .stats:last-child")?.textContent, $("#legend").textContent.includes("(index)"), all("#index-result tbody tr").length];
        const built = [$("#index-error").textContent, ...look()];
        await act.submit("#form-edge", "add", { u: "b", v: "d", weight: "5", attrs: "" });
        await act.commit();
        out[kind] = [fields, ...built, ...look(), $("#index-log").children.length];
      }
    }
    return out;
  })()`);
  check("the newer kinds of index are built, drawn, and follow a commit", same(newer, {
    triangles: ["policy", "", "1 triangle", true, 0, "2 triangles", true, 0, 2],
    core_numbers: ["policy", "", "degeneracy 2", true, 0, "degeneracy 2", true, 0, 2],
    spanning_forest: ["policy", "", "3 edges, total weight 6", true, 0, "3 edges, total weight 6", true, 0, 2],
    standing_query: ["query params policy", "", "4 rows", true, 4, "4 rows", true, 4, 2],
    strong_components: ["policy", "", "4 strongly connected components", true, 0, "4 strongly connected components", true, 0, 2],
    max_flow: ["source sink policy", "", "flow 1", true, 0, "flow 3", true, 0, 2],
    dominators: ["root policy", "", "4 nodes reachable", true, 0, "4 nodes reachable", true, 0, 2],
  }), JSON.stringify(newer));
  await evaluate(`$("#index-kind").value = "shortest_paths"; $("#index-kind").dispatchEvent(new Event("change", { bubbles: true })); $("#tab-edit").click()`);

  // --- A guaranteed bound is rounded up, or it would not be one.
  const bounds = await evaluate(`(async () => {
    const kind = (value) => { $("#index-kind").value = value; $("#index-kind").dispatchEvent(new Event("change", { bubbles: true })); };
    const { call } = chronograph;
    let bound;
    chronograph.call = async (...request) => { const answer = await call.apply(chronograph, request); bound = answer?.error_bound ?? bound; return answer; };
    kind("pagerank");
    const seen = await act.each(all("#sample option"), async ({ value }) => {
      await act.sample(value);
      return act.each([() => act.click($("#build-index")), async () => { await act.submit("#form-node", "add", { node: "one more", attrs: "" }); await act.commit(); }], async (step) => {
        await step();
        return [bound, $("#index-log li").textContent.match(/L1 error bound (.*)/)[1]];
      });
    });
    delete chronograph.call;
    kind("shortest_paths");
    return seen.flat();
  })()`);
  check("the bound of PageRank is shown rounded up", bounds.length > 10 && bounds.every(([bound, shown]) => Number(shown) >= bound && Number(shown) <= 1.0101 * bound), JSON.stringify(bounds));

  await marks(t);
  await answers(t);

  // --- The tools are tabs: one stop of the Tab key, the arrow keys between them, named panels.
  await evaluate(`act.sample("rail")`);
  const tab = () => evaluate(`({
    focused: document.activeElement.dataset.tab,
    selected: all("#tools [aria-selected=true]").map((e) => e.dataset.tab).join(),
    visible: all("[role=tabpanel]").filter((p) => !p.hidden && p.offsetParent).map((p) => p.id + " " + document.getElementById(p.getAttribute("aria-labelledby")).dataset.tab).join(),
    stops: all("#tools [role=tab]").filter((e) => e.tabIndex === 0).length,
  })`);
  const tabs = ["edit", "query", "algorithms", "index", "inspect"];
  await evaluate(`$("#clear-highlight").focus()`);
  const reach = async (condition, options) => {
    for (let i = 0; i < 12 && !(await evaluate(condition)); i++) await t.key("Tab", options);
    return evaluate(condition);
  };
  check("the Tab key reaches the tools", await reach(`document.activeElement.id === "tab-edit"`));
  const walked = [];
  for (let i = 0; i < 5; i++) {
    await t.key("ArrowRight");
    walked.push(await tab());
  }
  check("the arrow keys go from tool to tool", walked.every((w, i) => same(w, { focused: tabs[(i + 1) % 5], selected: tabs[(i + 1) % 5], visible: `panel-${tabs[(i + 1) % 5]} ${tabs[(i + 1) % 5]}`, stops: 1 })), JSON.stringify(walked));
  await t.key("ArrowLeft");
  const last = await tab();
  await t.key("Home");
  const first = await tab();
  await t.key("End");
  check("and so do Home and End", last.focused === "inspect" && first.focused === "edit" && (await tab()).focused === "inspect");
  await t.key("Home");
  await t.key("ArrowRight");
  await t.key("Tab");
  await t.key("Tab");
  const label = await evaluate(`[document.activeElement.id, document.activeElement.labels[0].textContent.trim()]`);
  check("Tab goes on into the chosen tool, where the query has a label", same(label, ["query-text", "Query"]), JSON.stringify(label));
  for (const name of tabs) {
    await evaluate(`$("#tab-${name}").click()`);
    await t.audit(`names, labels, tabs and IDs are sound in ${name}`);
  }

  // --- The keyboard alone: versions of every branch, nodes, edges and their history.
  const log = () => evaluate(`({ focused: document.activeElement.dataset?.version, viewed: $("#graph-log .viewed")?.dataset.version, title: $("#view-title").textContent, branch: $("#branch").value, selected: all('#graph-log [aria-selected="true"]').length, stops: all("#graph-log .commit").filter((e) => e.tabIndex === 0).length, scrub: $("#scrub").getAttribute("aria-valuetext") })`);
  await evaluate(`$("#form-branch button").focus()`);
  await t.key("Tab");
  const newest = await log();
  check("the versions are one stop of the Tab key, at the one that is viewed", newest.focused !== undefined && newest.focused === newest.viewed && newest.selected === 1 && newest.stops === 1 && newest.title.startsWith("Faster Nozomi"), JSON.stringify(newest));
  await t.key("ArrowDown");
  const maglev = await log();
  check("ArrowDown shows a commit of another branch without checking it out", maglev.title.startsWith("Chuo maglev") && maglev.focused === maglev.viewed && maglev.branch === "main" && maglev.stops === 1, JSON.stringify(maglev));
  await t.key("End");
  const oldest = await log();
  await t.key("ArrowUp");
  const above = await log();
  await t.key("Home");
  check("Home, End and ArrowUp work as in a list, and the time axis says where it is", oldest.title.startsWith("2024 timetable") && oldest.scrub === "1/3: 2024 timetable (t=2024)" && above.title.startsWith("Hokuriku line") && same(await log(), newest), JSON.stringify([oldest, above]));
  const names = await evaluate(`all("#graph-log .commit").map((e) => e.getAttribute("aria-label"))`);
  check("every version has a name", names.length === 5 && names[0].startsWith("Faster Nozomi: Nagoya–Kyoto 33 min, head of main, version ") && names[0].endsWith("time 2026, 26 nodes, 26 edges"), names[0]);

  const node = () => evaluate(`({ focused: document.activeElement.dataset?.id, selected: all('#canvas [aria-selected="true"]').map((e) => e.dataset.id).sort().join(), stops: all("#canvas .node").filter((e) => e.tabIndex === 0).length, heading: $("#inspector h3")?.textContent ?? "" })`);
  await evaluate(`$("#clear-highlight").focus()`);
  await t.key("Tab");
  const start = await node();
  check("the graph is one stop of the Tab key", start.focused === "Atami" && start.stops === 1, JSON.stringify(start));
  await t.key("ArrowRight");
  const second = await node();
  await t.key("End");
  const end = await node();
  await t.text("shin-o");
  const found = await node();
  check("arrow keys, End and the first letters go from node to node", second.focused === "Gifu-Hashima" && end.focused === "Toyohashi" && found.focused === "Shin-Osaka" && found.stops === 1, JSON.stringify([second, end, found]));
  await t.key("Enter");
  const one = await node();
  await t.text("k");
  await t.sleep(750);
  await t.text("ky");
  await t.key("Enter", { shift: true });
  const two = await node();
  check("Enter selects a node, Shift+Enter the edge to a second one, and the focus stays", one.focused === "Shin-Osaka" && one.selected === "Shin-Osaka" && one.heading === "Node Shin-Osaka" && two.focused === "Kyoto" && two.selected === "Kyoto,Shin-Osaka" && two.heading === "Edge Shin-Osaka – Kyoto", JSON.stringify([one, two]));
  const history = await evaluate(`[...$("#inspector").querySelectorAll("ol li")].map((e) => e.textContent)`);
  check("the inspector gives the edge's weight and history", history.length === 1 && /^absent → 14 in v\d+:0 2024 timetable$/.test(history[0]) && (await evaluate(`$("#inspector dd").textContent`)) === "14", JSON.stringify(history));
  await t.key("Escape");
  check("Escape clears the selection", (await node()).selected === "" && (await node()).focused === "Kyoto");
  const spoken = await evaluate(`(async () => { await act.sample("rail"); $("#index-source").value = "Tokyo"; await act.click($("#build-index")); return all("#canvas .node").filter((n) => ["Tokyo", "Omiya"].includes(n.dataset.id)).map((n) => n.getAttribute("aria-label")); })()`);
  check("a node's name says what the picture shows", same(spoken, ["Omiya, 24", "Tokyo, 0"]), JSON.stringify(spoken));

  // The same without the graph: two lists and the edges of a node, for the keyboard and for touch.
  await evaluate(`$("#tab-inspect").focus(); $("#tab-inspect").click()`);
  await t.key("Tab");
  await t.text("Nagoya");
  await t.key("Tab");
  const picked = await node();
  await t.text("Kyoto");
  await t.key("Tab");
  const edge = await node();
  check("two labelled lists select a node and an edge", picked.selected === "Nagoya" && picked.heading === "Node Nagoya" && edge.selected === "Kyoto,Nagoya" && edge.heading === "Edge Nagoya – Kyoto", JSON.stringify([picked, edge]));
  await evaluate(`$("#inspect-second").value = ""; $("#inspect-second").dispatchEvent(new Event("change")); await act.idle(); $("#inspect-second").focus()`);
  await reach(`document.activeElement.closest(".pg-edges li") !== null`);
  await t.key("Tab");
  await t.key("Enter");
  const followed = await evaluate(`[document.activeElement.tagName, document.activeElement.textContent, $("#inspect-node").value, $("#inspect-second").value]`);
  check("the edges of a node lead to the inspector of each", followed[0] === "H3" && followed[1].startsWith("Edge ") && followed[2] !== "" && followed[3] !== "", JSON.stringify(followed));
  await evaluate(`$("#tab-edit").click(); await act.submit("#form-node", "add", { node: "one", attrs: "" }); await act.submit("#form-node", "add", { node: "two" }); $("#pending button").focus()`);
  await t.key("Enter");
  const kept = await evaluate(`[$("#pending").children.length, document.activeElement.getAttribute("aria-label")]`);
  await t.key("Enter");
  check("unstaging keeps the focus in the list, then at the field below", same(kept, [1, "Unstage + node two"]) && (await evaluate(`document.activeElement.name`)) === "message", JSON.stringify(kept));
  await evaluate(`$("#graph-log .commit:last-of-type").dispatchEvent(new MouseEvent("click")); await act.idle(); $("#banner button").focus()`);
  await t.key("Enter");
  check("leaving a past version through the banner leads to the title", await evaluate(`document.activeElement.id === "view-title" && $("#banner").hidden`));

  // --- A phone: whatever the tools show, nothing is wider than the screen.
  const wide = [];
  const broken = [];
  for (const [graph, load] of [["rail", `act.sample("rail")`], ["a long ID", `act.open("long.cgs", ["x".repeat(300), "y"].map((id) => ({ op: "add_node", id, attrs: { note: "z".repeat(300) } })).concat([{ op: "add_edge", u: "x".repeat(300), v: "y", weight: 1 }]))`]]) {
    await t.emulate({ size: [1440, 900] });
    await evaluate(load);
    await evaluate(`(async () => {
      $("#query-text").value = "MATCH (n) RETURN n"; await act.click($("#run-query"));
      $("#algorithm").value = "pagerank"; $("#algorithm-args").value = "{}"; await act.click($("#run-algorithm"));
      await act.click($("#build-index"));
      const [id] = all("#canvas .node").map((n) => n.dataset.id);
      $("#inspect-node").value = id; $("#inspect-second").value = ""; $("#inspect-node").dispatchEvent(new Event("change")); await act.idle();
      await act.submit("#form-node", "add", { node: id, attrs: "" }); await act.commit();
    })()`);
    for (const width of [320, 360, 390, 1440]) {
      await t.emulate({ size: [width, 740] });
      for (const name of tabs) {
        const over = await evaluate(`(() => {
          $("#tab-${name}").click();
          const { clientWidth, scrollWidth } = document.documentElement;
          const out = all("main button, main input, main select, main textarea, main table, #view-title, #status").filter((e) => e.getClientRects().length && !e.closest(".pg-result, .pg-edges") && e.getBoundingClientRect().right > clientWidth);
          return scrollWidth > clientWidth || out.length ? [scrollWidth - clientWidth, ...out.map((e) => e.id || e.name || e.tagName)] : null;
        })()`);
        if (over) wide.push([graph, width, name, ...over]);
        const words = await t.broken("main label, main button:not(.pg-edges button)");
        if (words.length) broken.push([graph, width, name, ...words]);
      }
    }
  }
  check("the page fits a phone with every tool, also with an ID of 300 letters", wide.length === 0, JSON.stringify(wide));
  check("and no label is broken in the middle of a word", broken.length === 0, JSON.stringify(broken));
  await t.emulate({});
  await evaluate(`$("#tab-edit").click()`);

  // --- New nodes, on canvases of all sizes.
  await places(t);

  // --- Opposite arcs and loops: each has a stroke and a weight of its own, and can be picked.
  await evaluate(`(async () => {
    await act.sample("empty");
    for (const id of ["a", "b"]) await act.submit("#form-node", "add", { node: id, attrs: "" });
    for (const [u, v, weight] of [["a", "b", 11], ["b", "a", 22], ["a", "a", 3]]) await act.submit("#form-edge", "add", { u, v, weight });
    await act.commit();
    await act.submit("#form-edge", "set", { u: "a", v: "a", weight: "4" });
    await act.commit();
    await act.click($("#relayout"));
  })()`);
  await t.sleep(700);
  const drawn = () => evaluate(`(() => {
    const box = (e) => { const b = e.getBoundingClientRect(); return [b.left, b.top, b.right, b.bottom]; };
    return {
      edges: all("#canvas .edge").map((g) => ({ edge: g.dataset.edge, weight: g.querySelector("text").textContent, label: box(g.querySelector("text")), length: g.querySelector(".line").getTotalLength(), d: g.querySelector(".line").getAttribute("d"), stroke: getComputedStyle(g.querySelector(".line")).stroke, head: g.querySelector(".line").getAttribute("marker-end") })),
      nodes: all("#canvas .node .dot").map(box),
    };
  })()`);
  const apart = ([a, b, c, d], [e, f, g, i]) => c <= e || g <= a || d <= f || i <= b;
  const picture = await drawn();
  const boxes = [...picture.edges.map((e) => e.label), ...picture.nodes];
  check("two opposite arcs and a loop have three strokes and three weights, none on another or on a node",
    same(picture.edges.map((e) => e.weight), ["4", "11", "22"]) && picture.edges.every((e) => e.length > 40 && e.stroke !== "none" && e.head === "url(#arrow)") && boxes.every((b, i) => boxes.every((c, j) => i === j || apart(b, c))),
    JSON.stringify(picture));
  const halfway = (edge) => evaluate(`(() => {
    const line = all("#canvas .edge").find((g) => g.dataset.edge === ${JSON.stringify(edge)}).querySelector(".line");
    line.scrollIntoView({ block: "center" });
    const p = line.getPointAtLength(line.getTotalLength() / 2).matrixTransform(line.getScreenCTM());
    return [p.x, p.y];
  })()`);
  await evaluate(`$("#tab-inspect").click()`);
  const inspected = () => evaluate(`[$("#inspector h3").textContent, $("#inspector dd").textContent, all("#inspector ol li").map((e) => e.textContent.replace(/ in .*/, "")).join(), all("#canvas .edge.selected").map((e) => e.dataset.edge).join()]`);
  const loop = '["a","a"]';
  await press(await halfway('["b","a"]'));
  const back = await inspected();
  await press(await halfway(loop));
  const byPointer = await inspected();
  check("a click on an edge selects it, a loop as well", same(back, ["Edge b → a", "22", "absent → 22", '["b","a"]']) && same(byPointer, ["Edge a → a", "4", "absent → 3,3 → 4", loop]), JSON.stringify([back, byPointer]));
  await evaluate(`await act.click($("#clear-highlight")); $("#clear-highlight").focus()`);
  await t.key("Tab");
  await t.key("Enter");
  await t.key("Enter", { shift: true });
  check("so does Shift+Enter on the node that is selected", same(await inspected(), byPointer), JSON.stringify(await inspected()));
  const from = await centre(circle("a"));
  await t.mouse("mousePressed", ...from);
  await t.mouse("mouseMoved", from[0] + 40, from[1] + 60, { buttons: 1 });
  await t.mouse("mouseReleased", from[0] + 40, from[1] + 60);
  const dragged = await drawn();
  check("the edges follow a node that is moved", dragged.edges.every((e, i) => e.d !== picture.edges[i].d) && [...dragged.edges.map((e) => e.label)].every((b, i, list) => list.every((c, j) => i === j || apart(b, c))), JSON.stringify(dragged.edges.map((e) => e.d)));

  // --- A multigraph: each parallel edge has a key, and they change one by one.
  const parts = () => evaluate(`all("[data-graph]").map((e) => e.offsetParent !== null)`);
  await evaluate(`$("#tab-edit").click(); setAttr = (more) => act.submit("#form-attr", "set", { kind: "edge", ...more })`);
  check("the fields for parallel edges are hidden for other graphs", (await parts()).every((shown) => !shown));
  await evaluate(`act.open("services.cgs", [{ op: "add_node", id: "a" }, { op: "add_node", id: "b" },
    { op: "add_parallel_edge", u: "a", v: "b", key: "rail", weight: 10, attrs: { fare: 5 } }, { op: "add_parallel_edge", u: "a", v: "b", key: "air", weight: 1, attrs: { fare: 20 } }], { multigraph: true })`);
  const services = () => evaluate(`({ title: $("#view-title .meta").textContent.split(" · ")[2], drawn: all("#canvas .edge text").map((e) => e.textContent).join(), listed: all("#parallel li").map((e) => e.textContent) })`);
  /** Chooses a parallel edge from the list and changes it through the edge form. */
  const change = (key, button, values) => evaluate(`(async () => { await act.click(all("#parallel button").find((e) => e.textContent === ${JSON.stringify(key)})); await act.submit("#form-edge", "${button}", ${JSON.stringify(values)}); return all("#pending li").at(-1)?.firstChild.textContent; })()`);
  await press(await halfway('["a","b"]'));
  const opened = await services();
  check("a multigraph shows its parallel edges, and counts them apart from the pairs", (await parts()).slice(0, 2).every(Boolean) && same(opened, { title: "2 parallel edges between 1 pair of nodes", drawn: "1 (least of 2)", listed: ['air 1 {"fare": 20}', 'rail 10 {"fare": 5}'] }), JSON.stringify(opened));
  await evaluate(`await act.click($("#parallel button")); setAttr({ key: "ratio", value: "1.0" })`);
  const dearer = await change("air", "set", { weight: "40", attrs: "" });
  const staged = await services();
  await evaluate("act.commit()");
  const moved = await services();
  check("a new weight for the cheapest one moves the smallest weight of the pair", dearer === "~ weight a → b [air] = 40" && staged.listed[0] === 'air 40 {"fare": 20, "ratio": 1.0}' && staged.drawn === "1 (least of 2)" && moved.drawn === "10 (least of 2)", JSON.stringify([dearer, staged, moved]));
  const unknown = await evaluate(`(async () => { await act.submit("#form-edge", "set", { key: "ship", weight: "1" }); const one = $("#status").textContent; await act.submit("#form-edge", "remove", { key: "" }); return [one, $("#status").textContent, $("#pending").children.length]; })()`);
  check("an unknown or missing key is refused before it is staged", same(unknown, ["no edge with the key ship connects a and b", "enter the key of the edge: air, rail", 0]), JSON.stringify(unknown));
  await evaluate(`await act.submit("#form-edge", "add", { key: "", weight: "7", attrs: "" }); act.submit("#form-edge", "add", { key: '""', weight: "8", attrs: '{"fare": 1}' })`);
  const added = await services();
  await evaluate("act.commit()");
  check("a new one gets a free number for its key, or the key that was entered", same(added.listed.slice(2), ["2 7 {}", '"" 8 {"fare": 1}']) && same((await services()).listed.sort(), [...added.listed].sort()), JSON.stringify([added, await services()]));
  await evaluate(`act.submit("#form-attr", "remove", { kind: "edge", parallel: "air", key: "fare" })`);
  await change("2", "remove", {});
  await evaluate("act.commit()");
  content = await saved();
  check("the file holds what was changed, added and removed, and the rest as it was",
    same(content.parallel.map((e) => [e.key, e.weight, formatValue(e.attrs)]), [["", 8, '{"fare": 1}'], ["air", 40, '{"ratio": 1.0}'], ["rail", 10, '{"fare": 5}']]) && content.edges[0].weight === 8,
    JSON.stringify(content.parallel));
  await evaluate(`$("#tab-inspect").click(); $("#inspect-second").value = ""; $("#inspect-node").value = "b"; $("#inspect-node").dispatchEvent(new Event("change")); await act.idle(); $("#inspector .pg-edges button").click()`);
  const table = await evaluate(`[all("#inspector tbody tr").map((r) => [...r.cells].map((c) => c.textContent).join("|")), all("#inspector ol li").map((e) => e.textContent.replace(/ in .*/, "")).join(), $("#inspector h4").textContent]`);
  check("the inspector lists them, with the history of the smallest weight", same(table, [['""|8|{"fare": 1}', 'air|40|{"ratio": 1.0}', 'rail|10|{"fare": 5}'], "absent → 1,1 → 10,10 → 7,7 → 8", "History of the smallest weight"]), JSON.stringify(table));

  // What the form shows can be sent as it stands, also the numbers that JSON lacks.
  await evaluate(`(async () => {
    const { Float64 } = await import(new URL("chronograph.js", location.href));
    const attrs = { fare: 123, neg: -Infinity, odd: [Float64.fromBits("0xfff8000000000001")], one: new Float64(1), ratio: Infinity, unknown: NaN, zero: -0 };
    await act.open("limits.cgs", [{ op: "add_node", id: "a" }, { op: "add_node", id: "b" }, { op: "add_parallel_edge", u: "a", v: "b", key: "rail", weight: 10, attrs }], { multigraph: true });
    $("#tab-edit").click();
    for (const name of ["u", "v"]) { const f = $("#form-edge").elements[name]; f.value = { u: "a", v: "b" }[name]; f.dispatchEvent(new Event("input", { bubbles: true })); }
  })()`);
  const heavier = await change("rail", "set", { weight: "40" });
  const failure = await status();
  await evaluate("act.commit()");
  content = await saved();
  check("a new weight leaves infinities and the bits of a NaN as they are", heavier !== undefined && same(content.parallel.map((e) => [e.key, e.weight, formatValue(e.attrs)]), [["rail", 40, '{"fare": 123, "neg": -Infinity, "odd": [NaN(0xfff8000000000001)], "one": 1.0, "ratio": Infinity, "unknown": NaN, "zero": -0.0}']]), JSON.stringify([failure, content.parallel.map((e) => [e.key, e.weight, formatValue(e.attrs)])]));

  await staging(t, { engine, saved });
  await conflicts(t, { saved });

  // --- A cycle is marked with the edge that closes it.
  const cycle = (edges) => evaluate(`(async () => {
    await act.open("cycle.cgs", [..."abc"].map((id) => ({ op: "add_node", id })).concat(${JSON.stringify(edges)}.map(([u, v]) => ({ op: "add_edge", u, v, weight: 1 }))));
    $("#algorithm").value = "simple_cycles";
    $("#algorithm-args").value = "{}";
    await act.click($("#run-algorithm"));
    return [$("#algorithm-result").textContent, all("#canvas .edge.path").map((g) => g.dataset.edge).join(" "), all("#canvas .node.path").length];
  })()`);
  const [triangle, single] = [await cycle([["a", "b"], ["b", "c"], ["c", "a"]]), await cycle([["a", "a"], ["a", "b"]])];
  check("a cycle is drawn closed, and a loop as the edge that it is", same(triangle, ['[["a", "b", "c"]]', '["a","b"] ["b","c"] ["c","a"]', 3]) && same(single, ['[["a"]]', '["a","a"]', 1]), JSON.stringify([triangle, single]));

  // --- Pairs of a result that are no edges have lines of their own, and mark no edge the other way.
  const linked = async (edges, name, args) => {
    await evaluate(`act.open("links.cgs", [..."abcde"].map((id) => ({ op: "add_node", id })).concat(${JSON.stringify(edges)}.map(([u, v]) => ({ op: "add_edge", u, v, weight: 1 }))))`);
    return evaluate(`(async () => {
      $("#algorithm").value = ${JSON.stringify(name)};
      $("#algorithm-args").value = ${JSON.stringify(JSON.stringify(args))};
      await act.click($("#run-algorithm"));
      const links = all("#canvas .link");
      return { edges: all("#canvas .edge.marked").map((g) => g.dataset.edge).join(" "), links: links.map((g) => g.dataset.link).join(" "), drawn: links.every((g) => { const line = g.querySelector(".line"); return line.getTotalLength() > 20 && line.getAttribute("marker-end") === "url(#arrow)" && all("#canvas .edge .line").every((e) => e.getAttribute("d") !== line.getAttribute("d")); }), legend: all("#legend > span").map((e) => e.textContent) };
    })()`);
  };
  const says = "dominator_tree: from the immediate dominator of a node to the node";
  const chain = await linked([["a", "a"], ["a", "b"], ["b", "a"], ["b", "c"]], "dominator_tree", { root: "a" });
  check("a dominator tree is marked along the arcs, not against them", same(chain, { edges: '["a","b"] ["b","c"]', links: "", drawn: true, legend: [says] }), JSON.stringify(chain));
  const diamond = await linked([["a", "b"], ["a", "c"], ["b", "d"], ["c", "d"], ["d", "a"], ["d", "e"], ["e", "d"]], "dominator_tree", { root: "a" });
  check("a dominator without an arc to the node has a dotted line there, beside the arc back", same(diamond, { edges: '["a","b"] ["a","c"] ["d","e"]', links: '["a","d"]', drawn: true, legend: [says, "no edge of the graph"] }), JSON.stringify(diamond));
  const against = await linked([["b", "a"], ["c", "b"], ["a", "c"], ["a", "b"]], "bfs_edges", { source: "a", reverse: true });
  check("a search against the arcs marks the arcs that it follows", same([against.edges, against.links], ['["b","a"] ["c","b"]', ""]), JSON.stringify(against));
  const likely = await evaluate(`(async () => { await act.sample("rail"); $("#algorithm").value = "jaccard_coefficient"; $("#algorithm-args").value = "{}"; await act.click($("#run-algorithm")); return [all("#canvas .link").length, all("#canvas .link text").every((e) => Number(e.textContent) > 0), all("#canvas .edge.marked").length, all("#legend > span").map((e) => e.textContent)]; })()`);
  check("of the scores for pairs without an edge the best are drawn", same(likely, [10, true, 0, ["jaccard_coefficient: the best 10 of 299 pairs", "no edge of the graph"]]), JSON.stringify(likely));

  // --- A node has a number only if the algorithm gives it one, not if it is called like something else.
  const triads = "003 012 021C 021D 021U 030C 030T 102 111D 111U 120C 120D 120U 201 210 300".split(" ");
  await evaluate(`act.open("triads.cgs", ${JSON.stringify([...triads.map((id) => ({ op: "add_node", id })), ...[["012", "003"], ["021C", "003"], ["021D", "003"], ["021U", "012"]].map(([u, v]) => ({ op: "add_edge", u, v, weight: 1 }))])})`);
  const scores = await evaluate(`act.each(["triadic_census", "in_degree_centrality", "hits"], async (name) => {
    $("#algorithm").value = name;
    $("#algorithm").dispatchEvent(new Event("change", { bubbles: true }));
    await act.click($("#run-algorithm"));
    return [all("#algorithm-result th").map((e) => e.textContent).join(), all("#algorithm-result tbody tr").map((r) => [...r.cells].map((c) => c.textContent).join(" ")).slice(0, name === "hits" ? 1 : 2), all("#canvas .node .value").length, $('#canvas .node[data-id="003"]').getAttribute("aria-label"), $("#algorithm-result pre").textContent.match(/"[0-9]{3}[CDTU]?"/g).length, $("#legend").textContent.split(":")[0]];
  })`);
  check("the triads of a census are no nodes, also if there are nodes of these names, and what has a number is ranked", same(scores, [
    ["", [], 0, "003", 16, "Marks from queries, algorithms, diffs and indexes appear here."],
    ["node,value", ["003 0.2000", "012 0.0667"], 16, "003, 0.2000", 16, "in_degree_centrality"],
    ["node,authority", ["003 1.0000"], 16, "003, 1.0000", 32, "hits (authority)"],
  ]), JSON.stringify(scores));

  // --- The selected nodes as arguments, and those that the page proposes.
  await useSelection(t);
  await proposals(t);

  // --- Flows: complete arguments, and marks for what every commodity uses.
  const flow = (args) => evaluate(`(async () => {
    const args = ${JSON.stringify(args ?? null)};
    if (args) $("#algorithm-args").value = args;
    await act.click($("#run-algorithm"));
    return { args: $("#algorithm-args").value, error: $("#algorithm-error").textContent, legend: all("#legend > span").map((e) => e.textContent), edges: Object.fromEntries(all("#canvas .edge.marked").map((g) => {
      const line = g.querySelector(".line");
      return [g.dataset.edge, [g.querySelector("text").textContent.split(" · ")[1], line.hasAttribute("marker-start"), line.hasAttribute("marker-end"), getComputedStyle(line).stroke]];
    })) };
  })()`);
  await evaluate(`await act.sample("rail"); $("#tab-algorithms").click(); $("#algorithm").value = "multicommodity_flow"; $("#algorithm").dispatchEvent(new Event("change", { bubbles: true }))`);
  const proposed = await flow();
  check("the page proposes complete arguments for flows of several commodities", proposed.args === '{"commodities": [["Atami", "Toyohashi"]]}' && proposed.error === "" && same(proposed.legend, ["multicommodity_flow: value 8", "Atami → Toyohashi: 8"]) && same(Object.keys(proposed.edges), ['["Atami","Mishima"]', '["Hamamatsu","Shizuoka"]', '["Hamamatsu","Toyohashi"]', '["Mishima","Shizuoka"]']) && Object.values(proposed.edges).every(([label]) => label === "flow 8"), JSON.stringify(proposed));
  const taken = await evaluate(`(async () => {
    const [one, two] = [$("#inspect-node"), $("#inspect-second")];
    [one.value, two.value] = ["Omiya", "Kyoto"];
    one.dispatchEvent(new Event("change")); await act.idle();
    await act.click($("#fill-args"));
    return $("#algorithm-args").value;
  })()`);
  check("and takes the selected nodes for them", taken === '{"commodities": [["Omiya", "Kyoto"]]}', taken);
  const opposed = await flow('{"commodities":[["Tokyo","Nagoya",1],["Nagoya","Tokyo",1]]}');
  const used = Object.values(opposed.edges);
  check("two commodities against each other mark every edge between them, both ways", opposed.error === "" && same(opposed.legend, ["multicommodity_flow: value 2", "Tokyo → Nagoya: 1 of 1", "Nagoya → Tokyo: 1 of 1"]) && used.length === 9 && used.every(([label, start, end]) => label === "flow 1 + 1" && start && end), JSON.stringify(opposed));
  await evaluate(`act.sample("timetable")`);
  const directed = await flow('{"commodities":[["Tokyo","Osaka",10],["Osaka","Tokyo",10]]}');
  const [there, here] = [directed.edges['["Tokyo","Osaka"]'], directed.edges['["Osaka","Tokyo"]']];
  check("where each has edges of its own, they have its colour", Object.keys(directed.edges).length === 2 && there?.[0] === "flow 10" && here?.[0] === "flow 10" && there[3] === "rgb(37, 99, 235)" && here[3] === "rgb(219, 39, 119)" && same(directed.legend, ["multicommodity_flow: value 20", "Tokyo → Osaka: 10 of 10", "Osaka → Tokyo: 10 of 10"]), JSON.stringify(directed));
  const still = await evaluate(`(async () => {
    const where = () => all("#canvas .node").map((n) => n.getAttribute("transform")).join();
    await act.sample("rail");
    const before = where();
    $("#algorithm").value = "circular_layout";
    $("#algorithm-args").value = "{}";
    await act.click($("#run-algorithm"));
    await act.sample("rail");
    await new Promise((r) => setTimeout(r, 700));
    return where() === before;
  })()`);
  check("a layout still on its way does not move the nodes of the next graph", still);

  const more = { engine, saved, idle: () => raw.evaluate("act.idle()") };
  await rdf(raw, t, more);
  await stopping(raw, t, more);
});
