// Ontology Studio: the page. Every number shown here comes from an engine response held by
// studio.js (or from timing an engine call); this file only renders and wires the controls.
//
// SPDX-License-Identifier: MIT OR Apache-2.0

import { ChronographError, Float64 } from "../../playground/chronograph.js";
import { formatValue } from "../../playground/values.js";
import { FRAMES, watchFrames } from "../frames.js";
import { asAttributes, curie, EQUIVALENT_CLASS, EQUIVALENT_PROPERTY, exactText, FORMATS, keyText, literalTag, MAIN, pack, parseLiteral, parseParams, SH, SHOWN, Studio, unpack } from "./studio.js";

const $ = (id) => document.getElementById(id);
const VIEWS = ["sources", "alignment", "reasoning", "repair", "validation", "curators", "query", "export", "history"];
const CURATORS = ["alice", "bob"];
let studio = null;
let worker;
let bundle;
let serial = 0;
const journal = [];
const pending = new Map();
const cancelled = new Error("Stopped");

// Keep the Studio's pure display and history methods, with the engine reads
// supplied by the worker when it publishes a version.
class Display extends Studio {
  sourceStats(name) { return this.info.sources[name]; }
  caseStats() { return this.info.cases; }
  shapeStats() { return this.info.shapes; }
  backends() { return this.info.backends; }
  field(v, key) {
    const value = this.record(v)[key];
    if (value instanceof Error) throw value;
    return value;
  }
  names(v) { return this.field(v, "names"); }
  evaluate(v) { return this.field(v, "evaluation"); }
  reasoning(v) { return this.field(v, "reasoning"); }
  validation(v) { return this.field(v, "validation"); }
  mergeEffect(v) { return this.field(v, "effect"); }
  alignmentOf(v) { return this.field(v, "held"); }
  beside(v) { return this.field(v, "beside"); }
  handles() { return request("handles"); }
  watched() { return request("watched"); }
  query(...args) { return request("query", ...args); }
  holds(...args) { return request("holds", ...args); }
  diff(...args) { return request("diff", ...args); }
  forget() {
    if (this.result) request("forget").catch(report);
    this.result = null;
  }
}

function report(error) {
  if (error !== cancelled) showProblems([describeError(error)]);
}

function request(method, ...args) {
  return new Promise((resolve, reject) => {
    const id = ++serial;
    worker.postMessage(pack({ id, method, args }));
    pending.set(id, { resolve, reject });
  });
}

function end(error) {
  worker?.terminate();
  worker = null;
  for (const { reject } of pending.values()) reject(error);
  pending.clear();
}

async function start() {
  const current = new Worker(new URL("./worker.js", import.meta.url), { type: "module" });
  const display = new Display(null, bundle);
  worker = current;
  current.onerror = (e) => {
    if (current === worker) end(new Error(e.message));
  };
  current.onmessage = ({ data }) => {
    if (current !== worker) return;
    if (data.progress) return setStatus(data.progress);
    if (data.running) {
      $("stop").dataset.running = data.running;
      return;
    }
    const { id, result, error, changes, records, entry } = unpack(data);
    const task = pending.get(id);
    pending.delete(id);
    if (entry) journal.push(entry);
    if (changes) {
      if (changes.stopped?.error.details) changes.stopped.error = new ChronographError(changes.stopped.error.details);
      Object.assign(display, changes);
      for (const rec of records) display.install(rec);
    }
    if (error) task.reject(error.details ? new ChronographError(error.details) : new Error(error.message));
    else task.resolve(result);
  };
  display.info = await request("start", { bundle, journal });
  display.rules = display.info.rules;
  studio = display;
  window.studio = display;
}

const S = {
  view: "sources",
  branch: MAIN,
  version: null,
  search: { clinic: "", registry: "" },
  alignment: { filter: "all", text: "" },
  further: new Set(), // the rows, by the ID of their control, that show everything that is said about their axiom
  validation: { severity: "all", text: "" },
  explained: new Map(), // key -> steps shown below an item
  check: null,
  repair: null,
  method: "auto",
  merge: null,
  query: { backend: "cypher", example: 0, text: null, params: "{}", explained: null, exact: false }, // no text: that of the example
  exported: null,
  importing: "",
  diff: null,
};

// ---------------------------------------------------------------- helpers

function h(tag, props = {}, ...children) {
  const e = document.createElement(tag);
  for (const [k, v] of Object.entries(props ?? {})) {
    if (v === undefined || v === null || v === false) continue;
    if (k === "class") e.className = v;
    else if (k.startsWith("on")) e.addEventListener(k.slice(2), v);
    else if (k === "value") e.value = v;
    else e.setAttribute(k, v === true ? "" : v);
  }
  for (const c of children.flat(Infinity)) if (c !== null && c !== undefined && c !== false) e.append(c instanceof Node ? c : String(c));
  return e;
}

/** Gives a panel its new content; as in h(), null stands for nothing (replaceChildren would write it). */
function fill(panel, ...children) {
  panel.replaceChildren(...children.filter((c) => c !== null));
}

function fmt(n, digits = 0) {
  if (n === null || n === undefined) return "–";
  if (typeof n === "bigint") return n.toLocaleString("en-US");
  return Number(n).toLocaleString("en-US", { minimumFractionDigits: digits, maximumFractionDigits: digits });
}
const ms = (x) => (x === undefined || x === null ? "–" : `${fmt(x, x < 10 ? 2 : 1)} ms`);
const ratio = (x) => (x === null || x === undefined || Number.isNaN(x) ? "–" : fmt(x, 3));
const plural = (n, one, many = `${one}s`) => `${fmt(n)} ${n === 1 ? one : many}`;

/** An RDF literal: its text in quotes, then the language or datatype that tells it from others with
 * the same text. */
function literal(parts, title) {
  const tag = literalTag(parts, studio.prefixes);
  const quote = () => h("span", { class: "muted" }, '"');
  return h("span", { class: "literal", title }, quote(), parts.value, quote(), tag ? h("span", { class: "tag" }, tag) : null);
}

/** An RDF term by its node ID: a literal, or the name that a version gives a resource (of several versions,
 * the first one that has any) and the ontology it belongs to. */
function term(id, ...versions) {
  const parts = parseLiteral(id);
  if (parts) return literal(parts, id);
  const name = studio.name(id, ...versions);
  const which = studio.ontologyName(id);
  const title = id;
  const badge = which ? h("span", { class: `ns ${which.toLowerCase()}` }, h("span", { class: "sr" }, " ("), which, h("span", { class: "sr" }, ")")) : null;
  return h("span", { class: "term", title }, name, badge);
}

const chip = (text, cls = "") => h("span", { class: `chip ${cls}` }, text);
const stat = (value, label) => h("div", { class: "stat" }, h("b", {}, value), h("span", {}, label));
/** A button. Every control has an ID of its own, by which render() finds it again in a new panel; those
 * of a list also name the list (`data-list`). Not every browser gives a clicked button the focus. */
const button = (label, onclick, props = {}) =>
  h("button", { type: "button", class: "act", onclick: (e) => (e.currentTarget.focus(), onclick(e)), ...props }, label);

/** What somebody has chosen in the fields that only an action reads, by their IDs. A view is drawn anew after
 * every action and when somebody comes back to it. The choice must be there then, or the next click would
 * merge or undo something else. */
const chosen = new Map();
const kept = (id) => ({ id, onchange: (e) => chosen.set(id, e.target.type === "checkbox" ? e.target.checked : e.target.value) });

/** A list of `[value, label]` to choose from: it stands where somebody has put it, or else at `usual`. */
function choice(id, options, usual) {
  const value = [chosen.get(id), usual].find((x) => options.some(([v]) => v === x));
  return h("select", kept(id), options.map(([v, label]) => h("option", { value: v, selected: v === value }, label)));
}

/** A table or a derivation in a frame of its own (frames.js); long tables have a `.scroll` frame. */
const wide = (content) => h("div", { class: "wide" }, content);

function table(caption, head, rows, numericCols = []) {
  return h(
    "table",
    {},
    caption ? h("caption", {}, caption) : null,
    h("thead", {}, h("tr", {}, head.map((x, i) => h("th", { scope: "col", class: numericCols.includes(i) ? "num" : null }, x)))),
    h(
      "tbody",
      {},
      rows.map((r) =>
        h(
          "tr",
          { class: r.class ?? null },
          (r.cells ?? r).map((x, i) => h("td", { class: numericCols.includes(i) ? "num" : null }, x)),
        ),
      ),
    ),
  );
}

function setStatus(text) {
  $("status").textContent = text;
}

function describeError(e) {
  if (!(e instanceof ChronographError)) return String(e?.message ?? e);
  let text = `${e.name}: ${e.message}`;
  for (const c of e.details.conflicts ?? []) text += `\n  • ${c.message}`;
  return text;
}

function showProblems(problems) {
  const box = $("alert");
  box.hidden = !problems.length;
  box.textContent = problems.join("\n");
}

/** What to say about a watched query that ended with an error (studio.stopped). */
const watchEnded = (w) => `The query watched on ${w.branch} failed on version ${w.at} and is no longer watched: ${describeError(w.error)}. The commit itself went through.`;

/** Runs an action that may commit, then shows its result; keeps the focus where it was. */
async function act(fn) {
  const main = $("studio");
  if (main.inert) return;
  const control = document.activeElement;
  main.setAttribute("aria-busy", "true");
  const [known, ended] = [studio.order.length, studio.stopped?.at];
  const problems = [];
  try {
    let message = fn();
    if (message instanceof Promise) {
      main.inert = true;
      $("stop").hidden = false;
      $("stop").focus({ preventScroll: true });
      message = await message;
    }
    if (message) setStatus(message);
  } catch (e) {
    if (e === cancelled) return;
    problems.push(describeError(e));
    // An action of several commits can fail after the first one: what is committed stands.
    if (studio.order.length > known) setStatus(committed(studio.record(studio.order.at(-1))));
  }
  if (studio.stopped && studio.stopped.at !== ended) problems.push(watchEnded(studio.stopped));
  showProblems(problems);
  main.inert = false;
  $("stop").hidden = true;
  delete $("stop").dataset.running;
  control.focus({ preventScroll: true });
  main.setAttribute("aria-busy", "false");
  render();
}

/** The status line for a new version: what moved and how. */
function moved(rec) {
  const parts = [`${rec.message} → version ${rec.version} on ${rec.branch}`];
  parts.push(`reasoner ${rec.reasoner.mode} (${ms(rec.timing.reasoner)})`);
  parts.push(`validator ${rec.validator.mode} (${ms(rec.timing.validator)})`);
  parts.push(`alignment query ${rec.alignment.mode} (${ms(rec.timing.alignment)})`);
  return parts.join(" · ");
}

function committed(rec) {
  S.branch = rec.branch;
  S.version = rec.version;
  return moved(rec);
}

const curatorOf = (branch) => (branch === MAIN ? "curator" : branch);
const viewed = () => studio.record(S.version);

/** A button that saves `text` as a file (a blob URL made on demand and released at once). */
function download(id, name, text, type = "text/plain") {
  return button(`Download ${name}`, () => {
    const url = URL.createObjectURL(new Blob([text], { type: `${type};charset=utf-8` }));
    const a = h("a", { href: url, download: name });
    document.body.append(a);
    a.click();
    a.remove();
    setTimeout(() => URL.revokeObjectURL(url), 0);
  }, { id });
}

// ---------------------------------------------------------------- explanations

function factText(step, version) {
  const f = step.fact;
  const named = (id) => term(id, version);
  const corr = step.relation === "triple" && [EQUIVALENT_CLASS, EQUIVALENT_PROPERTY].includes(f[1]) && studio.ontologyName(f[0]) && studio.ontologyName(f[2]);
  switch (step.relation) {
    case "triple":
      return h("span", { class: corr ? "corr" : null }, named(f[0]), " ", h("span", { class: "mono" }, curie(f[1], studio.prefixes)), " ", named(f[2]));
    case "unsat":
      return h("span", {}, named(f[0]), " is unsatisfiable");
    case "ptype":
      return h("span", {}, "an instance of ", named(f[0]), " is a ", named(f[1]));
    case "pval":
      return h("span", {}, "an instance of ", named(f[0]), " has ", h("span", { class: "mono" }, curie(f[1], studio.prefixes)), " ", named(f[2]));
    case "class":
      return h("span", {}, named(f[0]), " is a class");
    case "inconsistent":
      return h("span", {}, "inconsistency ", h("span", { class: "mono" }, f[0]), ": ", f.slice(1).filter((x) => x !== "").map((x, i) => [i ? ", " : "", named(x)]));
    default:
      return h("span", { class: "mono" }, `${step.relation}(${f.map((x) => (typeof x === "string" ? curie(x, studio.prefixes) : String(x))).join(", ")})`);
  }
}

/** A derivation in a version as nested lists: the conclusion first, then its premises; a step that several
 * steps share is spelled out once and referenced by number elsewhere. */
function derivation(steps, version, datalog = false) {
  const rules = datalog ? null : studio.ruleTable();
  const shown = new Set();
  const item = (i) => {
    const s = steps[i];
    if (shown.has(i)) return h("li", {}, h("span", { class: "muted" }, `(step ${i + 1}, above)`), " ", datalog ? s.relation : factText(s, version));
    shown.add(i);
    const rule = datalog ? (s.kind === "rule" ? s.text : s.kind) : s.rule;
    const note = rules?.get(s.rule)?.note ?? rules?.get(String(s.rule).replace(/^class:/, ""))?.note;
    const text = datalog
      ? h("span", { class: "mono" }, `${s.relation}(${s.fact.map((x) => (typeof x === "string" ? curie(x, studio.prefixes) : formatValue(x))).join(", ")})`)
      : factText(s, version);
    return h(
      "li",
      {},
      h("span", { class: "muted small" }, `${i + 1}. `),
      text,
      " ",
      rule ? h("span", { class: "rule chip", title: note ?? null }, rule) : null,
      " ",
      h("span", { class: "muted small" }, s.kind),
      s.premises?.length ? h("ol", { class: "why" }, s.premises.map(item)) : null,
    );
  };
  return wide(h("ol", { class: "why", "aria-label": "Derivation" }, item(0)));
}

function explainToggle(key, label, version, fn) {
  const open = S.explained.has(key);
  return [
    h("button", { type: "button", class: "link", "aria-expanded": String(open), id: `why-${key}`, onclick: () => act(async () => {
      if (open) S.explained.delete(key);
      else S.explained.set(key, await fn());
      return null;
    }) }, open ? "Hide the explanation" : label),
    open ? (S.explained.get(key) ? derivation(S.explained.get(key), version) : h("p", { class: "muted" }, "No derivation.")) : null,
  ];
}

// ---------------------------------------------------------------- header

function renderKpis() {
  const rec = viewed();
  const c = studio.sourceStats("clinic");
  const r = studio.sourceStats("registry");
  const evaluation = studio.evaluate(rec.version);
  const validation = studio.validation(rec.version);
  const t = (step) => studio.timings.find((x) => x.step === step)?.ms;
  const items = [
    ["Clinic", `${fmt(c.classes)} classes`, `${fmt(c.triples)} triples · ${fmt(c.synonyms)} synonyms`],
    ["Registry", `${fmt(r.classes)} classes`, `${fmt(r.triples)} triples · ${fmt(r.unlabeled.length)} without a label`],
    ["Alignment", plural(rec.alignment.row_count, "correspondence"), `F1 ${ratio(evaluation.f1)} · precision ${ratio(evaluation.precision)} · recall ${ratio(evaluation.recall)}`],
    ["Reasoning", plural(rec.reasoner.unsatisfiable, "unsatisfiable class", "unsatisfiable classes"), `${plural(rec.reasoner.inconsistencies, "inconsistency", "inconsistencies")} · ${fmt(rec.reasoner.triples)} entailed triples`],
    ["Validation", plural(validation.violations, "violation"), `${plural(validation.warnings, "warning")} · ${fmt(rec.validator.focus_nodes)} focus nodes`],
    ["Timings", `${ms(t("align"))} align`, `load ${ms(t("load"))} · reason ${ms(t("reason (integrated)"))} · integrate ${ms(t("integrate"))}`],
  ];
  $("kpis").replaceChildren(...items.map(([k, v, small]) => h("div", {}, h("dt", {}, k), h("dd", {}, v, h("small", {}, small)))));
}

function renderBar() {
  const branch = $("branch");
  branch.replaceChildren(...[...studio.branches.keys()].map((b) => h("option", { value: b, selected: b === S.branch }, `${b} (head ${studio.branches.get(b)})`)));
  const version = $("version");
  version.replaceChildren(
    ...studio.order.map((v) => {
      const rec = studio.record(v);
      return h("option", { value: v, selected: v === S.version }, `${v} · ${rec.branch} · ${rec.message}`);
    }),
  );
}

// ---------------------------------------------------------------- sources

function classTree(name) {
  const stats = studio.sourceStats(name);
  const { vocab } = stats;
  const query = S.search[name].trim().toLowerCase();
  const children = new Map();
  const roots = [];
  for (const c of vocab.classes) {
    const ps = (vocab.parents.get(c) ?? []).filter((p) => vocab.classes.has(p));
    if (!ps.length) roots.push(c);
    for (const p of ps) children.set(p, [...(children.get(p) ?? []), c]);
  }
  const label = (c) => vocab.labels.get(c) ?? curie(c, studio.prefixes);
  const byLabel = (a, b) => label(a).localeCompare(label(b));
  const matches = (c) => [label(c), ...(vocab.synonyms.get(c) ?? []), curie(c, studio.prefixes)].some((x) => x.toLowerCase().includes(query));
  const keep = new Map();
  const visit = (c, depth) => {
    if (depth > 40) return false;
    if (keep.has(c)) return keep.get(c);
    const any = (children.get(c) ?? []).map((x) => visit(x, depth + 1)).some(Boolean);
    const ok = !query || matches(c) || any;
    keep.set(c, ok);
    return ok;
  };
  roots.forEach((c) => visit(c, 0));
  const node = (c, depth) => {
    if (!keep.get(c)) return null;
    const syn = vocab.synonyms.get(c);
    const text = [
      query && matches(c) ? h("mark", {}, label(c)) : label(c),
      syn ? h("span", { class: "syn" }, ` (${syn.join("; ")})`) : null,
      vocab.labels.has(c) ? null : h("span", { class: "syn" }, " no label"),
    ];
    const kids = (children.get(c) ?? []).filter((x) => keep.get(x)).sort(byLabel);
    if (!kids.length || depth > 40) return h("div", { class: "leaf", title: c }, text);
    return h("details", { open: query ? true : depth < 1 }, h("summary", { title: c }, text, h("span", { class: "syn" }, ` · ${kids.length}`)), kids.map((k) => node(k, depth + 1)));
  };
  return h("div", { class: "tree", role: "group", "aria-label": `Classes of the ${name}` }, roots.sort(byLabel).map((c) => node(c, 0)));
}

function sourceCard(name) {
  const o = studio.m.ontologies[name];
  const s = studio.sourceStats(name);
  const id = `search-${name}`;
  return h(
    "div",
    { class: "box" },
    h("h3", {}, o.title, " ", h("span", { class: `term` }, h("span", { class: `ns ${o.short.toLowerCase()}` }, o.short))),
    h("p", { class: "small muted" }, h("span", { class: "mono" }, o.iri), " · prefix ", h("span", { class: "mono" }, `${o.prefix}:`)),
    h("div", { class: "stats" }, stat(fmt(s.triples), "triples"), stat(fmt(s.classes), "classes"), stat(fmt(s.properties), "properties"), stat(fmt(s.synonyms), "synonyms"), stat(fmt(s.unlabeled.length), "classes without a label")),
    h("label", { for: id }, "Find a class "),
    h("input", {
      type: "search",
      id,
      value: S.search[name],
      placeholder: "label, synonym or IRI",
      oninput: (e) => {
        S.search[name] = e.target.value;
        const tree = classTree(name);
        e.target.closest(".box").querySelector(".tree").replaceWith(tree);
      },
    }),
    classTree(name),
    h("p", { class: "small" }, h("a", { href: `data/${studio.m.files[name]}` }, `${studio.m.files[name]}`), " (Turtle, as generated)"),
  );
}

function renderSources(panel) {
  const cases = studio.caseStats();
  const shapes = studio.shapeStats();
  panel.replaceChildren(
    h("h2", { tabindex: "-1" }, "Sources"),
    h("p", {}, "The clinic's classification is the root of the curated lineage; the case reports are its first commit, and the registry is integrated through the alignment in the next. The registry keeps its own lineage: it is a source, not a branch."),
    h("div", { class: "grid2" }, sourceCard("clinic"), sourceCard("registry")),
    h(
      "div",
      { class: "grid2" },
      h(
        "div",
        { class: "box" },
        h("h3", {}, "Case reports"),
        h("div", { class: "stats" }, stat(fmt(cases.cases), "cases"), stat(fmt(cases.patients), "patients"), ...cases.bySource.map(([s, n]) => stat(fmt(n), `coded by the ${s}`)), stat(fmt(cases.triples), "triples with the clinic")),
        h("p", { class: "small" }, "Each case has an ID, a patient, an onset date, a diagnosis code of either ontology and often a site. Some reports carry deliberate errors for the validator to find. ", h("a", { href: `data/${studio.m.files.cases}` }, studio.m.files.cases)),
      ),
      h(
        "div",
        { class: "box" },
        h("h3", {}, "SHACL shapes"),
        wide(table(null, ["Shape", "Targets", "Property shapes", "Severity"], shapes.map((s) => [curie(s.shape, studio.prefixes), s.targets.map((t) => curie(t, studio.prefixes)).join(", ") || "referenced", fmt(s.properties), s.severity ? curie(s.severity, studio.prefixes) : "sh:Violation"]), [2])),
        h("p", { class: "small" }, "A diagnosis must lead to the clinic's Disease or Injury, and a site to its Anatomical entity, through subclass links and the alignment's equivalences in either direction. ", h("a", { href: `data/${studio.m.files.shapes}` }, studio.m.files.shapes)),
      ),
    ),
    h(
      "div",
      { class: "box" },
      h("h3", {}, "Engine timings in this tab"),
      wide(table(null, ["Step", "Time"], studio.timings.map((t) => [t.step, ms(t.ms)]), [1])),
      h("p", { class: "small muted" }, "Measured around each engine call with performance.now(). The manifest of the data, with the reference alignment and the injected errors: ", h("a", { href: "data/bundle.json" }, "bundle.json"), "."),
    ),
  );
}

// ---------------------------------------------------------------- alignment

const pairName = (r) => `${r.kind}-${curie(r.source, studio.prefixes)}=${curie(r.target, studio.prefixes)}`;
const furtherId = (r) => `more-${S.view}-${pairName(r)}`;

/** How many statements about the axiom of a row its columns do not show, if there are any. On demand, all that
 * a version says about it is there, each annotation by itself: what goes with the axiom, and what stays. */
function further(r, version) {
  if (!r.more) return null;
  const id = furtherId(r);
  const box = h("div", {});
  const part = (label, statements) => {
    const by = new Map(statements.map(([reifier]) => [reifier, []]));
    for (const statement of statements) by.get(statement[0]).push(statement);
    const annotations = [...by.values()].map((says) => asAttributes(says)).filter((says) => says.length);
    return annotations.length ? [h("div", { class: "muted" }, label), h("ul", {}, annotations.map((says) => h("li", {}, attributes(says, version))))] : [];
  };
  const write = () => request("about", r, version).then(({ holds, own, others }) => {
    fill(box, ...part(holds ? "Removing the axiom also removes:" : "The axiom is absent, but annotated:", own), ...part(holds ? "What others say stays:" : "Others say:", others));
  }).catch((e) => {
    if (e !== cancelled) fill(box, `This cannot be shown: ${describeError(e)}`);
  });
  if (S.further.has(id)) write();
  const details = h("details", { class: "more", open: S.further.has(id), ontoggle: () => {
    S.further[details.open ? "add" : "delete"](id);
    if (details.open && !box.hasChildNodes()) write();
  } }, h("summary", { id }, plural(r.more, "more statement"), h("span", { class: "sr" }, ` about ${studio.title(r, version)}`)), box);
  return details;
}

function renderAlignment(panel) {
  const rec = viewed();
  const e0 = studio.candidateEvaluation;
  const e1 = studio.evaluate(rec.version);
  const rows = studio.candidateTable(rec.version);
  const f = S.alignment;
  const passes = (r) => {
    if (f.filter === "held" && !r.held) return false;
    if (f.filter === "absent" && (r.held || r.missed)) return false;
    if (f.filter === "wrong" && r.reference) return false;
    if (f.filter === "missed" && !r.missed) return false;
    if (f.filter === "curated" && (!r.held || (r.held.provenance.length && r.held.provenance.every((who) => who === "aligner")))) return false;
    const text = f.text.trim().toLowerCase();
    return !text || [r.source, r.target, studio.name(r.source, rec.version), studio.name(r.target, rec.version)].some((x) => x.toLowerCase().includes(text));
  };
  const head = studio.head(S.branch);
  const where = head.version === rec.version ? S.branch : `${S.branch} (head ${head.version})`;
  const row = (r) => {
    const [verb, method] = r.held ? ["Reject", "reject"] : ["Accept", "accept"];
    return {
      class: r.held ? "held" : null,
      cells: [
        term(r.source, rec.version),
        term(r.target, rec.version),
        r.kind,
        r.sure === null ? confidence(r, rec.version) : h("div", { class: "bar-cell" }, h("i", { style: `width:${Math.round(r.sure * 100)}%` }), h("span", {}, confidence(r, rec.version))),
        said(r.matcher, rec.version, r.missed ? "not found" : "–"),
        r.reference ? chip("yes", "yes") : chip("no", "no"),
        [r.held ? said(r.held.provenance, rec.version, "held") : "–", further(r, rec.version)],
        button(verb, () => act(async () => committed(await request(method, r, S.branch, curatorOf(S.branch)))), {
          id: `pair-${pairName(r)}`, "data-list": "pairs", "aria-label": `${verb} ${studio.title(r, rec.version)} on ${S.branch}`, "aria-describedby": r.more ? furtherId(r) : null,
        }),
      ],
    };
  };
  const list = longList(rows, passes, (visible) => table(
    `Commits go to ${where} as ${curatorOf(S.branch)}`,
    ["Clinic", "Registry", "Kind", "Confidence", "Evidence", "Reference", `Held by ${rec.version}`, "Action"],
    visible.map(row),
  ));
  const thresholdId = "align-threshold";
  panel.replaceChildren(
    h("h2", { tabindex: "-1" }, "Alignment"),
    h("p", {}, "The aligner proposes candidates from labels, synonyms and the subclass structure. A version holds the correspondences whose axioms it contains; accepting or rejecting one is a commit on the selected branch, recorded with the curator's provenance as annotations of the axiom."),
    h(
      "div",
      { class: "grid2" },
      h("div", { class: "box" }, h("h3", {}, "Candidates of the aligner"), h("div", { class: "stats" }, stat(fmt(studio.candidates.length), "candidates"), stat(ratio(e0.precision), "precision"), stat(ratio(e0.recall), "recall"), stat(ratio(e0.f1), "F1"))),
      h("div", { class: "box" }, h("h3", {}, `Held by version ${rec.version}`), h("div", { class: "stats" }, stat(fmt(rec.alignment.row_count), "correspondences"), stat(ratio(e1.precision), "precision"), stat(ratio(e1.recall), "recall"), stat(ratio(e1.f1), "F1"))),
    ),
    h(
      "div",
      { class: "box" },
      h("div", { class: "row" },
        h("label", { for: thresholdId }, "Threshold "),
        h("input", { type: "number", ...kept(thresholdId), min: "0", max: "1", step: "0.05", value: chosen.get(thresholdId) ?? String(studio.alignOptions?.threshold ?? 0.6) }),
        h("label", {}, h("input", { type: "checkbox", ...kept("align-structural"), checked: chosen.get("align-structural") ?? studio.alignOptions?.structural !== false }), " structural matchers"),
        button("Run the aligner again", () => act(async () => {
          const threshold = Number($(thresholdId).value);
          const found = await request("align", { threshold, structural: $("align-structural").checked });
          return `The aligner proposed ${plural(found.length, "candidate")} in ${ms(studio.timings.at(-1).ms)}; the curated versions are unchanged.`;
        }), { id: "run-align" }),
      ),
      h("div", { class: "row" },
        h("label", { for: "align-filter" }, "Show "),
        h("select", { id: "align-filter", onchange: (e) => { f.filter = e.target.value; list.fill(); } },
          [["all", "all"], ["held", "held by this version"], ["absent", "candidates not held"], ["wrong", "not in the reference"], ["missed", "reference pairs the aligner missed"], ["curated", "written by a curator"]]
            .map(([v, l]) => h("option", { value: v, selected: f.filter === v }, l))),
        h("label", { for: "align-text" }, "Search "),
        h("input", { type: "search", id: "align-text", value: f.text, oninput: (e) => { f.text = e.target.value; list.fill(); } }),
        list.count,
      ),
      list.frame,
    ),
  );
}

/** The rows of a long table that pass its filters, and how many they are. The fields above the table
 * only `fill` it anew and stay themselves, with the focus, the caret and what an input method is
 * still composing. */
function longList(rows, passes, draw, noun = "rows") {
  const list = { count: h("span", { class: "muted small", role: "status" }), frame: h("div", { class: "scroll" }) };
  list.fill = () => {
    const visible = rows.filter(passes);
    list.count.textContent = `${fmt(visible.length)} of ${fmt(rows.length)} ${noun}`;
    list.frame.replaceChildren(draw(visible));
    watchFrames(list.frame);
  };
  list.fill();
  return list;
}
// ---------------------------------------------------------------- reasoning

function statsTable(stats, keys) {
  return wide(table(null, ["Counter", "Value"], keys.filter((k) => k in stats).map((k) => [k.replaceAll("_", " "), stats[k] === null ? "–" : fmt(stats[k])]), [1]));
}

function modeLine(index, time) {
  return h("p", {}, "Mode ", chip(index.mode, index.mode), ` in ${ms(time)}`, index.stats.reason ? h("span", { class: "small muted" }, ` — ${index.stats.reason}`) : null);
}

function renderReasoning(panel) {
  const rec = viewed();
  const r = studio.reasoning(rec.version);
  const s = r.summary;
  const check = S.check && S.check.version === rec.version ? S.check : null;
  panel.replaceChildren(
    h("h2", { tabindex: "-1" }, "Reasoning"),
    h("p", {}, "An OWL 2 RL reasoner (Datalog rules from the specification) built once on the clinic's ontology follows every version with index_at: insertions and deletions are maintained incrementally, and a change that undoes too much of the result rebuilds with the reason recorded. Class-level rules decide which named classes can have no instance."),
    h(
      "div",
      { class: "grid2" },
      h(
        "div",
        { class: "box" },
        h("h3", {}, `Version ${rec.version}`),
        h("div", { class: "stats" }, stat(fmt(s.triples), "entailed triples"), stat(fmt(s.inferred), "inferred"), stat(fmt(s.classes), "classes"), stat(fmt(s.facts), "facts"), stat(fmt(s.unsatisfiable), "unsatisfiable"), stat(fmt(s.inconsistencies), "inconsistencies")),
        modeLine(s, r.ms),
        statsTable(s.stats, ["version_steps", "changed_facts", "inserted_facts", "deleted_facts", "overdeleted_facts", "rederived_facts", "derivations", "iterations", "work", "copied_blocks"]),
      ),
      h(
        "div",
        { class: "box" },
        h("h3", {}, "Incremental equals fresh"),
        h("p", { class: "small" }, "Builds a new reasoner on the viewed version and compares every count and the lists of unsatisfiable classes and inconsistencies with the reasoner that followed the history."),
        button("Compare with a fresh reasoner", () => act(async () => {
          const out = await request("checkReasoner", rec.version);
          S.check = { ...out, version: rec.version };
          return out.equal ? `Equal: fresh ${ms(out.freshMs)}, incremental ${ms(out.incrementalMs)}.` : "Different results: please report this.";
        }), { id: "check-reasoner", class: "act primary" }),
        check
          ? h("div", { class: "stats" }, stat(check.equal ? "equal" : "DIFFERENT", "results"), stat(ms(check.freshMs), "fresh build"), stat(ms(check.incrementalMs), `${check.incremental.mode} update`))
          : null,
      ),
    ),
    h(
      "div",
      { class: "box" },
      h("h3", {}, `Unsatisfiable classes (${fmt(r.unsatisfiable.length)})`),
      r.unsatisfiable.length
        ? h("ul", {}, r.unsatisfiable.map((c) => h("li", {}, term(c, rec.version), " ", h("span", { class: "mono small muted" }, curie(c, studio.prefixes)), " · ", explainToggle(`unsat-${rec.version}-${c}`, "Explain", rec.version, () => request("explainClass", rec.version, c)))))
        : h("p", { class: "muted" }, "None: the integrated ontology is coherent."),
    ),
    h(
      "div",
      { class: "box" },
      h("h3", {}, `Inconsistencies (${fmt(r.inconsistencies.length)})`),
      r.inconsistencies.length
        ? h("ul", {}, r.inconsistencies.map((x, i) => h("li", {}, h("span", { class: "mono" }, x.rule), " ", x.terms.map((t, k) => [k ? ", " : "", term(t, rec.version)]), " · ", explainToggle(`inc-${rec.version}-${i}`, "Explain", rec.version, () => request("explainInconsistency", rec.version, x)))))
        : h("p", { class: "muted" }, "None."),
    ),
  );
}

// ---------------------------------------------------------------- repair

function renderRepair(panel) {
  const rec = viewed();
  const result = S.repair;
  const head = studio.head(S.branch);
  const children = [
    h("h2", { tabindex: "-1" }, "Repair"),
    h("p", {}, "The repair reads every correspondence the viewed version holds as its OWL axiom and finds the correspondences to remove so that no class becomes unsatisfiable, losing as little confidence as possible (exact: a minimum-weight hitting set of the conflicts; greedy: in order of confidence). It reasons over the version's own ontologies, curators' fixes included. Applying it is a commit."),
    h(
      "div",
      { class: "box row" },
      h("label", { for: "repair-method" }, "Method "),
      h("select", { id: "repair-method", onchange: (e) => { S.method = e.target.value; } }, ["auto", "exact", "greedy"].map((m) => h("option", { value: m, selected: S.method === m }, m))),
      button(`Compute the repair of version ${rec.version}`, () => act(async () => {
        S.repair = await request("computeRepair", rec.version, S.method);
        return `Repair computed in ${ms(S.repair.ms)}: ${plural(S.repair.removed.length, "correspondence")} to remove.`;
      }), { class: "act primary", id: "compute-repair" }),
    ),
  ];
  if (result) {
    const named = (id) => term(id, result.version);
    const removed = result.removed.map(({ index, conflicts }) => ({ c: result.alignment[index], conflicts }));
    children.push(
      h(
        "div",
        { class: "box" },
        h("h3", {}, `Repair of version ${result.version}`, result.version !== rec.version ? h("span", { class: "muted small" }, ` (viewing ${rec.version})`) : null),
        h("div", { class: "stats" }, stat(result.method, "method"), stat(result.optimal ? "yes" : "no", "optimal"), stat(fmt(result.loss, 3), "confidence lost"), stat(fmt(result.removed.length), "removed"), stat(fmt(result.conflicts.length), "conflicts"), stat(fmt(result.unsatisfiable.length), "classes it fixes"), stat(fmt(result.preexisting.length), "unsatisfiable anyway"), stat(fmt(result.updates), "reasoner updates"), stat(ms(result.ms), "time")),
        result.reason ? h("p", { class: "small muted" }, result.reason) : null,
        removed.length
          ? wide(table("Correspondences to remove", ["Clinic", "Registry", "Kind", "Confidence", "Evidence", "Reference", "Provenance", "Resolves"], removed.map(({ c, conflicts }) => [named(c.source), named(c.target), c.kind, confidence(c, result.version), said(c.matcher, result.version), studio.inReference(c) ? chip("yes", "yes") : chip("no", "no"), [said(c.provenance, result.version), further(c, result.version)], conflicts.map((k) => `#${k + 1}`).join(" ")]), [3]))
          : h("p", { class: "muted" }, "Nothing to remove: the alignment makes no class unsatisfiable."),
        result.unsure ? h("p", { class: "small muted" }, `${plural(result.unsure, "correspondence")} of this version ${result.unsure === 1 ? "has" : "have"} no confidence from 0 to 1. The repair takes such an axiom for certain.`) : null,
        removed.length
          ? button(`Apply: commit the removals on ${S.branch}`, () => act(async () => {
            const out = await request("applyRepair", result, S.branch);
            S.repair = null;
            return committed(out);
          }), { class: "act primary", id: "apply-repair", disabled: head.version !== result.version })
          : null,
        removed.length && head.version !== result.version
          ? h("p", { class: "small muted" }, `${S.branch} is at version ${head.version}, for which this repair was not computed.`)
          : null,
      ),
    );
    if (result.conflicts.length) {
      children.push(
        h(
          "div",
          { class: "box" },
          h("h3", {}, "Conflicts"),
          h("ol", {}, result.conflicts.map((k, i) => h("li", { id: `conflict-${i}` },
            named(k.class), " becomes unsatisfiable with ",
            k.correspondences.map((j) => result.alignment[j]).map((c, n) => [n ? " and " : "", named(c.source), " = ", named(c.target), " (", c.kind === "property" ? "properties, " : "", confidence(c, result.version), ")"]),
            h("details", {}, h("summary", {}, "Derivation"), derivation(k.explanation, result.version)),
          ))),
        ),
      );
    }
    if (result.preexisting.length) {
      children.push(
        h(
          "div",
          { class: "box" },
          h("h3", {}, "Unsatisfiable without the alignment"),
          h("p", { class: "small" }, "These classes are unsatisfiable in the ontologies themselves: removing correspondences cannot help; a change of the ontologies (or undoing one) can."),
          h("ul", {}, result.preexisting.map((c) => h("li", {}, named(c), " · ", explainToggle(`pre-${result.version}-${c}`, "Explain", result.version, () => request("explainClass", result.version, c))))),
        ),
      );
    }
  }
  panel.replaceChildren(...children);
}

// ---------------------------------------------------------------- validation

function renderValidation(panel) {
  const rec = viewed();
  const v = studio.validation(rec.version);
  const s = v.summary;
  const f = S.validation;
  const passes = (r) => {
    if (f.severity !== "all" && r.severity !== `${SH}${f.severity}`) return false;
    const text = f.text.trim().toLowerCase();
    return !text || [r.focus_node, r.path ?? "", r.value ?? "", studio.name(r.focus_node, rec.version), r.value ? studio.name(r.value, rec.version) : "", r.constraint_component, ...r.messages].some((x) => x.toLowerCase().includes(text));
  };
  const list = longList(v.results, passes, (visible) => table(null, ["Focus node", "Path", "Value", "Constraint", "Severity", "Message"], visible.map((r) => [
    term(r.focus_node, rec.version),
    r.path ? h("span", { class: "mono" }, curie(r.path, studio.prefixes)) : "–",
    r.value ? term(r.value, rec.version) : "–",
    r.constraint_component.replace(SH, "sh:"),
    chip(r.severity.replace(SH, "").toLowerCase(), { [`${SH}Violation`]: "rebuild", [`${SH}Warning`]: "warning" }[r.severity] ?? "info"),
    r.messages.map((x) => parseLiteral(x)?.value ?? x).join(" "),
  ])), "results");
  const report = S.report && S.report.version === rec.version ? S.report : null;
  panel.replaceChildren(
    h("h2", { tabindex: "-1" }, "Validation"),
    h("p", {}, "A SHACL validator built once follows every version: an update finds the focus nodes whose validation can read a changed triple (a backward search over the shapes' paths), validates only those again and keeps every other result. The diagnosis check walks subclass links and the alignment's equivalences, so curating the alignment changes which cases conform."),
    h(
      "div",
      { class: "grid2" },
      h(
        "div",
        { class: "box" },
        h("h3", {}, `Version ${rec.version}`),
        h("div", { class: "stats" }, stat(v.conforms ? "yes" : "no", "conforms"), stat(fmt(v.violations), "violations"), stat(fmt(v.warnings), "warnings"), stat(fmt(v.infos), "infos"), stat(fmt(s.focus_nodes), "focus nodes")),
        modeLine(s, v.ms),
        statsTable(s.stats, ["version_steps", "changed_triples", "affected_focus_nodes", "validated_focus_nodes", "inserted_results", "removed_results", "search_steps", "work", "copied_blocks"]),
      ),
      h(
        "div",
        { class: "box" },
        h("h3", {}, "Report graph"),
        h("p", { class: "small" }, "The validation report as RDF (sh:ValidationReport), written by the engine."),
        button("Write the report as Turtle", () => act(async () => {
          S.report = { version: rec.version, text: await request("reportTurtle", rec.version) };
          return `Report of version ${rec.version}: ${fmt(S.report.text.length)} characters.`;
        }), { id: "write-report" }),
        report ? download("save-report", `report-${rec.version.replace(":", "-")}.ttl`, report.text, "text/turtle") : null,
      ),
    ),
    h(
      "div",
      { class: "box" },
      h("div", { class: "row" },
        h("label", { for: "val-severity" }, "Severity "),
        h("select", { id: "val-severity", onchange: (e) => { f.severity = e.target.value; list.fill(); } },
          [["all", "all"], ["Violation", "violations"], ["Warning", "warnings"], ["Info", "infos"]].map(([x, l]) => h("option", { value: x, selected: f.severity === x }, l))),
        h("label", { for: "val-text" }, "Search "),
        h("input", { type: "search", id: "val-text", value: f.text, oninput: (e) => { f.text = e.target.value; list.fill(); } }),
        list.count,
      ),
      list.frame,
    ),
  );
}

// ---------------------------------------------------------------- curators

function branchRows() {
  return [...studio.branches.entries()].map(([b, v]) => {
    const rec = studio.record(v);
    const val = studio.validation(v);
    return { class: b === S.branch ? "current" : null, cells: [b, v, rec.message, fmt(rec.alignment.row_count), fmt(rec.reasoner.unsatisfiable), fmt(val.violations), button("View", () => act(() => { S.branch = b; S.version = v; return `Viewing ${b} at ${v}.`; }), { id: `view-branch-${b}`, "aria-label": `View the head of ${b}` })] };
  });
}

function renderCurators(panel) {
  const merge = S.merge;
  const curatorBox = (who) => {
    const pending = studio.pendingSteps(who);
    const done = studio.order.filter((v) => studio.record(v).scenario?.curator === who);
    return h(
      "div",
      { class: "box" },
      h("h3", {}, `${who[0].toUpperCase()}${who.slice(1)}'s branch`, studio.branches.has(who) ? h("span", { class: "muted small" }, ` · head ${studio.branches.get(who)}`) : null),
      h("ol", { class: "steps" },
        done.map((v) => {
          const rec = studio.record(v);
          return h("li", { class: "done" }, `${studio.m.scenario[who][rec.scenario.index].message} — ${v}, reasoner `, chip(rec.reasoner.mode, rec.reasoner.mode), ` ${plural(rec.reasoner.unsatisfiable, "unsatisfiable class", "unsatisfiable classes")}`);
        }),
        pending.map((step, k) => h("li", {}, step.message, " ", button(k === 0 ? "Commit" : "Commit (after the steps above)", () => act(async () => committed(await request("applyStep", who, step.index, step))), { disabled: k !== 0, id: `step-${who}-${step.index}`, "data-list": `steps-of-${who}`, "aria-label": `Commit ${step.message} on ${who}` }))),
      ),
      pending.length > 1 ? button("Commit all remaining steps", () => act(async () => {
        let rec;
        for (const step of studio.pendingSteps(who)) rec = await request("applyStep", who, step.index, step);
        return committed(rec);
      }), { id: `steps-${who}` }) : null,
    );
  };
  const others = [...studio.branches.keys()].filter((b) => b !== MAIN);
  const children = [
    h("h2", { tabindex: "-1" }, "Curators"),
    h("p", {}, "Two curators work on branches of main. Their scenario fixes the registry's errors the reasoner found, accepts correspondences back with their names on them, and adds axioms of their own. Merging is a three-way merge of the changes: identical changes combine, different changes to the same triple conflict. A merge without conflicts can still be incoherent, and only the reasoner sees that."),
    h("p", { class: "small muted" }, studio.m.scenario.notes.conflict, " ", studio.m.scenario.notes.semantic),
    h("div", { class: "grid2" }, CURATORS.map(curatorBox)),
    h(
      "div",
      { class: "box" },
      h("h3", {}, "Merge"),
      others.length
        ? h("div", { class: "row" },
          h("label", { for: "merge-from" }, "Merge "),
          choice("merge-from", others.map((b) => [b, b]), merge?.from),
          h("label", { for: "merge-into" }, " into "),
          choice("merge-into", [...studio.branches.keys()].map((b) => [b, b]), merge?.into ?? MAIN),
          button("Merge", () => act(async () => {
            const from = $("merge-from").value;
            const into = $("merge-into").value;
            if (from === into) throw new Error("choose two different branches");
            return tried(await request("merge", into, from));
          }), { class: "act primary", id: "merge" }))
        : h("p", { class: "muted" }, "Commit a curator's first step to start their branch."),
      merge?.conflicts ? conflictView(merge) : null,
      merge?.record ? mergeResult(merge.record) : null,
    ),
    h("div", { class: "box" }, h("h3", {}, "Branches"), wide(table(null, ["Branch", "Head", "Last commit", "Correspondences", "Unsatisfiable", "Violations", ""], branchRows(), [3, 4, 5]))),
    undoBox(),
  ];
  panel.replaceChildren(...children);
}

/** The value of an annotation: strings in quotes, floats with a decimal point, other literals (value
 * objects) with their language or datatype, resources by the names of a version. */
function annotation(x, version) {
  if (x !== null && typeof x === "object") {
    if ("@id" in x) return term(x["@id"], version);
    if ("@value" in x) return literal({ value: x["@value"], language: x["@language"], direction: x["@direction"], datatype: x["@type"] });
  }
  return formatValue(x);
}

const listed = (values, show, none) => (values.length ? values.map((x, i) => [i ? ", " : "", show(x)]) : none);
/** Who or what the annotations of a correspondence name in a version, strings without quotes. */
const said = (values, version, none = "–") => listed(values, (x) => (typeof x === "string" && x ? x : annotation(x, version)), none);
/** How sure a correspondence is: a number from 0 to 1, or what is said if that is none. */
const confidence = (c, version) => (c.sure === null ? listed(c.confidence, (x) => annotation(x, version), "–") : fmt(c.sure, 3));

/** What an attribute is called: a name of its own, or the property, which can have a compact name. */
function attributeName(name) {
  const compact = curie(name, studio.prefixes);
  return compact.startsWith("<") ? name : compact;
}

/** Attributes `[name, value]`, with the names of a version. */
const attributes = (list, version) => list.map(([k, x], i) => [i ? "; " : "", `${attributeName(k)} `, annotation(x, version)]);

/** What a parallel edge holds, with the names of a version. */
function record(value, version) {
  if (value === null) return h("span", { class: "muted" }, "absent");
  const all = Object.entries(value.attrs ?? {});
  return h("span", { class: "small" }, all.length ? attributes(all, version) : "no annotations");
}

/** What a version says about the triple of a conflict (`said`): the triple with its own annotations, between which
 * somebody chooses, and what others say beside it, which merges by itself. */
function side({ holds, own, others }, version) {
  const [mine, beside] = [own, others].map((statements) => attributes(asAttributes(statements), version));
  const absent = h("span", { class: "muted" }, mine.length ? "absent, but annotated: " : "absent");
  return [
    h("span", { class: "small" }, holds ? null : absent, mine.length || !holds ? mine : "no annotations"),
    beside.length ? h("div", { class: "small muted" }, "beside it: ", beside) : null,
  ];
}

/** Shows what came of a merge: the new version, or its conflicts, each with the choice that was made for
 * it already if it is just what it was at the last try. */
function tried(merge) {
  const made = new Map((S.merge?.conflicts ?? []).map((c, i) => [formatValue(c), S.merge.choices[i]]));
  S.merge = { ...merge, choices: (merge.conflicts ?? []).map((c) => made.get(formatValue(c)) ?? "ours") };
  return merge.record ? committed(merge.record) : `${plural(merge.conflicts.length, "conflict")}: nothing was merged yet.`;
}

function conflictView(merge) {
  const { into, from, ours, theirs, conflicts, choices } = merge;
  const found = `The three-way merge of ${from} (${theirs.version}) into ${into} (${ours.version}) found ${plural(conflicts.length, "conflict")}`;
  const moved = studio.movedSince(merge);
  if (moved.length) {
    return h(
      "div",
      {},
      h("p", { id: "merge-moved" }, `${found}. Since then, ${moved.map((b) => `${b} has moved on to ${studio.head(b).version} (${studio.head(b).message})`).join(", and ")}: what is in conflict now can be something else. Merge again to see it.`),
      button(`Merge ${from} into ${into} again`, () => act(async () => tried(await request("merge", into, from))), { class: "act primary", id: "merge-again" }),
    );
  }
  const named = (id) => term(id, ours.version, theirs.version);
  const { base, said } = merge;
  const row = (c, i) => h("tr", {},
    h("td", {}, named(c.edge[0]), " ", h("span", { class: "mono" }, keyText(c.key, studio.prefixes)), " ", named(c.edge[1])),
    h("td", {}, base ? side(said[0][i], base.version) : record(c.base ?? null, ours.version)),
    h("td", {}, side(said[1][i], ours.version)),
    h("td", {}, side(said[2][i], theirs.version)),
    h("td", {}, h("fieldset", { class: "row" }, h("legend", { class: "sr" }, `Conflict ${i + 1}`),
      ["ours", "theirs"].map((x) => h("label", {}, h("input", { type: "radio", name: `keep-${i}`, id: `keep-${i}-${x}`, value: x, checked: choices[i] === x, onchange: () => { choices[i] = x; } }), ` ${x === "ours" ? into : from}`)))),
  );
  return h(
    "div",
    {},
    h("p", {}, `${found}. Choose a side for each: the triple with its annotations, or its absence. The other side gives way with a commit, and the merge runs again.`),
    said.some((list) => list?.some(({ others }) => others.length)) ? h("p", { class: "small muted" }, "What stands beside a triple is said by others and merges by itself, whichever side is kept.") : null,
    wide(h("table", {},
      h("caption", {}, "Conflicts"),
      h("thead", {}, h("tr", {}, ["Element", "Base", into, from, "Keep"].map((x) => h("th", { scope: "col" }, x)))),
      h("tbody", {}, conflicts.map(row)),
    )),
    button("Resolve and merge", () => act(async () => tried(await request("resolve", merge, choices))), { class: "act primary", id: "resolve" }),
  );
}

/** What came of a merge: the classes that it made unsatisfiable, those that were so before, and those that are
 * no longer, as far as the reasoners of the two versions tell. */
function mergeResult(rec) {
  const { version } = rec;
  const { inputs, arisen, inherited, settled } = studio.mergeEffect(version);
  const place = (input) => `${input.branch} (${input.version})`;
  const [ours, theirs] = inputs.map(place);
  const classes = (n) => plural(n, "class", "classes");
  const list = (iris, note = () => null) => h("ul", {}, iris.map((c) => h("li", {}, term(c, version), note(c), " · ", explainToggle(`merge-${version}-${c}`, "Explain", version, () => request("explainClass", version, c)))));
  const before = new Map(inherited.map(({ iri, from }) => [iri, `, in ${from.map(place).join(" and ")}`]));
  return h(
    "div",
    { id: "merge-result" },
    h("p", {}, `Merged ${rec.merged[1]} into ${rec.branch} as version ${version}. Reasoner `, chip(rec.reasoner.mode, rec.reasoner.mode), ` in ${ms(rec.timing.reasoner)}.`),
    arisen.length
      ? [
        h("p", {}, inputs.some((input) => input.unsatisfiable.length)
          ? `No conflict shows it, but ${classes(arisen.length)} ${arisen.length === 1 ? "is unsatisfiable now that was" : "are unsatisfiable now that were"} satisfiable in both ${ours} and ${theirs}:`
          : `No conflict shows it, but the merged ontology has ${plural(arisen.length, "unsatisfiable class", "unsatisfiable classes")}, and both ${ours} and ${theirs} were coherent:`),
        list(arisen),
        h("p", { class: "small" }, "The explanation shows the axioms from both that meet. Undo one of them below."),
      ]
      : null,
    inherited.length
      ? [
        h("p", {}, `${classes(inherited.length)} ${inherited.length === 1 ? "was" : "were"} unsatisfiable before this merge:`),
        list([...before.keys()], (c) => before.get(c)),
        h("p", { class: "small" }, "The merge has not caused that. The Repair view finds the correspondences to remove, and what the ontologies themselves have wrong."),
      ]
      : null,
    settled.length ? h("p", {}, `${classes(settled.length)} that ${settled.length === 1 ? "was" : "were"} unsatisfiable before ${settled.length === 1 ? "is" : "are"} satisfiable now: `, settled.map((c, i) => [i ? ", " : "", term(c, version)]), ".") : null,
    arisen.length || inherited.length ? null : h("p", {}, "The merged ontology is coherent."),
  );
}

function undoBox() {
  const undoable = studio.undoable(S.branch);
  const candidates = studio.order.filter((v) => undoable.has(v));
  return h(
    "div",
    { class: "box" },
    h("h3", {}, "Undo a commit"),
    candidates.length
      ? h("div", { class: "row" },
        h("label", { for: "undo-version" }, "Commit "),
        choice("undo-version", candidates.map((v) => [v, `${v} · ${studio.record(v).branch} · ${studio.record(v).message}`]), candidates.at(-1)),
        button(`Undo it on ${S.branch}`, () => act(async () => committed(await request("undo", $("undo-version").value, S.branch))), { id: "undo" }))
      : h("p", { class: "muted" }, "No commit to undo yet."),
    h("p", { class: "small muted" }, "The commits of the branch's history and those that a merge brought into it can be undone: revert applies the inverse of the commit's own change with the three-way rule, as a new commit. Undoing that one brings the change back."),
  );
}

// ---------------------------------------------------------------- query

function renderQuery(panel) {
  const q = S.query;
  const backends = studio.backends();
  const backend = backends.find((b) => b.id === q.backend);
  const examples = backend.examples;
  if (q.text === null) {
    q.text = examples[q.example].text;
    q.params = JSON.stringify(examples[q.example].params ?? {}, null, 1);
  }
  const rec = viewed();
  const { result } = studio;
  /** Another language or example: the answer on display is not its answer. */
  const choose = (chosen) => {
    studio.forget();
    S.query = { ...S.query, ...chosen, explained: null, history: null };
    render();
  };
  const watch = studio.watch;
  /** The query and its parameters as they stand in the form. */
  const typed = () => {
    S.query.text = $("query-text").value;
    if ($("query-params")) S.query.params = $("query-params").value;
    return { text: S.query.text, params: $("query-params") ? parseParams(S.query.params) : {} };
  };
  fill(
    panel,
    h("h2", { tabindex: "-1" }, "Query"),
    h("p", {}, "Watch Cypher or SPARQL SELECT and ASK on a branch, or see their answers over time up to the viewed version. SPARQL updates commit on the selected branch. Datalog explains every fact it derives."),
    h(
      "div",
      { class: "box" },
      h("fieldset", { class: "row" }, h("legend", {}, "Language"),
        backends.map((b) => h("label", { title: b.enabled ? null : b.unavailable }, h("input", { type: "radio", name: "backend", id: `language-${b.id}`, value: b.id, checked: b.id === q.backend, disabled: !b.enabled, onchange: () => choose({ backend: b.id, example: 0, text: null }) }), ` ${b.label}${b.enabled ? "" : " (unavailable)"}`))),
      h("div", { class: "row" },
        h("label", { for: "query-example" }, "Example "),
        h("select", { id: "query-example", onchange: (e) => {
          const i = Number(e.target.value);
          choose({ example: i, text: examples[i].text, params: JSON.stringify(examples[i].params ?? {}, null, 1) });
        } }, examples.map((x, i) => h("option", { value: String(i), selected: i === q.example }, x.title))),
      ),
      h("label", { for: "query-text" }, "Text"),
      h("textarea", { id: "query-text", rows: "12", spellcheck: "false", oninput: (e) => { S.query.text = e.target.value; } }, q.text),
      backend.id !== "datalog" ? [h("label", { for: "query-params" }, "Parameters (JSON)"), h("textarea", { id: "query-params", rows: "3", spellcheck: "false", oninput: (e) => { S.query.params = e.target.value; } }, q.params)] : null,
      h("div", { class: "row" },
        button(`Run on version ${rec.version}`, () => act(async () => {
          const { text, params } = typed();
          const out = await request("ask", backend.id, rec.version, text, params, examples[q.example]?.show ?? null);
          studio.result = out;
          S.query.explained = null;
          return `${plural(out.rows.length, "row")} in ${ms(out.ms)}.`;
        }), { class: "act primary", id: "run-query" }),
        // Only the engine can tell for sure whether a text is a query or an update, so both are there.
        backend.id === "sparql"
          ? button(`Commit the update on ${S.branch}`, () => act(async () => {
            const { text, params } = typed();
            const example = examples[q.example];
            const out = await request("update", "sparql", S.branch, text, text === example.text ? example.title.replace(/^Update: /, "") : "SPARQL update", params);
            studio.forget();
            return `${committed(out)} · ${plural(out.update.operations, "operation")}, ${plural(out.update.deleted, "quad")} deleted, ${fmt(out.update.inserted)} inserted in ${ms(out.update.ms)}`;
          }), { id: "run-update" })
          : null,
        backend.id !== "datalog" ? button("Over time", () => act(async () => {
          const { text, params } = typed();
          q.history = await request("queryHistory", backend.id, rec.version, text, params);
          q.offset = 0;
          return `${plural(q.history.spans.length, "span")} across ${plural(q.history.stats.versions, "version")}.`;
        }), { id: "query-history" }) : null,
        backend.id !== "datalog"
          ? button(`Watch on ${S.branch}`, () => act(async () => {
            const { text, params } = typed();
            const w = await request("startWatch", S.branch, text, params, backend.id);
            return `Watching ${plural(w.index.row_count, "row")} on ${S.branch}: every later commit there moves the standing query.`;
          }), { id: "watch" })
          : null,
      ),
    ),
    q.history ? querySpans(q) : null,
    result ? queryResult(result) : null,
    watch || studio.stopped ? watchFeed(watch ?? studio.stopped) : null,
  );
}

function querySpans(q) {
  const { spans, columns, version, query, rdf } = q.history;
  const open = (v, id) => button(v, () => act(() => {
    S.version = v;
    return `Viewing version ${v}.`;
  }), { id, "aria-label": `View version ${v}` });
  const page = (label, step) => button(label, () => {
    q.offset += step;
    render();
  }, { id: `spans-${label}`, disabled: q.offset + step < 0 || q.offset + step >= spans.length });
  return h("div", { class: "box" },
    h("h3", {}, `Over time through version ${version}`),
    h("pre", {}, query),
    h("p", {}, "Each occurrence has a span. Open a version to run the query there. An empty solution (ASK true) is shown as true."),
    spans.length ? wide(table("Answer spans", [...(columns.length ? columns : ["Answer"]), "Present from", "First absent"],
      spans.slice(q.offset, q.offset + SHOWN).map(({ row, since, until }, i) => [
        ...(row.length ? row.map((x) => h("span", { class: "literal mono" }, exactText(x, rdf))) : ["true"]),
        open(since, `since-${i}`), until ? open(until, `until-${i}`) : `Still present at ${version}`,
      ]))) : h("p", {}, "No rows in this history."),
    spans.length > SHOWN ? h("div", { class: "row" }, page("Previous", -SHOWN), `${q.offset + 1}–${Math.min(q.offset + SHOWN, spans.length)} of ${spans.length}`, page("Next", SHOWN)) : null,
  );
}

const IRI = /^https?:\/\/[^\s<>"{}|\\^`]+$/;

/** A value of an answer on a version: RDF terms by their names there, numbers with all their digits, text as
 * it is. `literals` are the strings that are RDF literals; if the answer is `rdf`, every other string is a
 * resource. */
function cell(x, { literals, version, rdf = false }) {
  if (x === null || x === undefined) return h("span", { class: "muted" }, "–");
  if (typeof x === "string") {
    if (rdf || literals.has(x) || IRI.test(x)) return term(x, version);
    return x === "" ? h("span", { class: "muted" }, "(no text)") : h("span", { class: "literal" }, x);
  }
  if (typeof x === "bigint" || Number.isSafeInteger(x)) return Object.is(x, -0) ? "-0.0" : fmt(x);
  if (typeof x === "object" && !(x instanceof Float64)) return h("span", { class: "mono small" }, formatValue(x));
  return formatValue(x);
}

function queryResult(result) {
  const datalog = result.backend === "datalog";
  const rows = result.rows.slice(0, SHOWN);
  const { exact } = S.query;
  const show = (x) => (exact ? h("span", { class: "literal mono" }, exactText(x, result.rdf)) : cell(x, result));
  return h(
    "div",
    { class: "box" },
    h("h3", {}, `Result on version ${result.version}`),
    h("p", { class: "small muted" }, `${plural(result.rows.length, "row")} in ${ms(result.ms)}`, result.rows.length > rows.length ? ` (the first ${rows.length} shown)` : "", datalog ? ` · relation ${result.relation}; every relation: ${Object.entries(result.relations).map(([k, n]) => `${k} ${n}`).join(", ")}` : ""),
    h("p", { class: "small" }, h("label", { title: "RDF terms as in N-Triples, other values as JSON, without names and with every digit" }, h("input", { type: "checkbox", id: "query-exact", checked: exact, onchange: (e) => { S.query.exact = e.target.checked; render(); } }), " exact values")),
    h("div", { class: "scroll" }, table(null, [...result.columns, ...(datalog ? [""] : [])], rows.map((r, i) => [...r.map(show), ...(datalog ? [button("Explain", () => act(async () => {
      S.query.explained = { row: i, steps: await request("explainFact", { index: result.index, relation: result.relation }, r) };
      return null;
    }), { id: `explain-${i}`, "aria-label": `Explain row ${i + 1}` })] : [])]))),
    S.query.explained ? h("div", {}, h("h3", {}, `Why row ${S.query.explained.row + 1} holds`), S.query.explained.steps ? derivation(S.query.explained.steps, result.version, true) : h("p", {}, "No derivation.")) : null,
  );
}

function watchFeed(w) {
  const rows = (list, feed) => (list.length ? list.map((r) => h("div", {}, r.length ? r.map((x, i) => [i ? " · " : "", cell(x, feed)]) : "true")) : "–");
  return h(
    "div",
    { class: "box" },
    h("h3", {}, w.error ? `The query watched on ${w.branch} until version ${w.version}` : `Watched query on ${w.branch}`),
    h("pre", {}, w.text),
    w.index.maintained === false ? h("p", { class: "small" }, "This query is evaluated afresh at each commit.") : null,
    w.error
      ? h("p", { class: "small", id: "watch-ended" }, `It fails on the data of version ${w.at}: ${describeError(w.error)}`)
      : h("p", { class: "small" }, `Standing query at version ${w.version}: ${plural(w.index.row_count, "row")}. Commit on ${w.branch} to see its change feed.`),
    w.error ? null : button("Stop watching", () => act(async () => { await request("stopWatch"); return "Stopped watching."; }), { id: "stop-watch" }),
    w.feed.length
      ? wide(table("Change feed", ["Version", "Commit", "Mode", "Added", "Removed", "Time", "Reason for rebuild"], w.feed.map((f) => [f.version, f.message, chip(f.mode, f.mode), rows(f.added, f), rows(f.removed, { ...f, version: f.from }), ms(f.ms), f.stats.reason ?? "–"]), [5]))
      : null,
  );
}

// ---------------------------------------------------------------- export

/** What the document of an import says that its version does not have. */
function leftOut({ version, dropped, dropped_count: count }) {
  return h("div", { id: "import-dropped" },
    h("p", { class: "small" }, `The import of version ${version} left out ${plural(count, "statement")} that RDF cannot express${count > dropped.length ? `, the first ${dropped.length} shown` : ""}.`),
    h("div", { class: "scroll" }, table("Left out by the import", ["Reason", "Value", "Line", "Column"], dropped.map((d) => [d.reason.replaceAll("_", " "), h("span", { class: "literal mono" }, d.value), d.line, d.column]), [2, 3])));
}

function renderExport(panel) {
  const rec = viewed();
  const out = S.exported;
  const format = FORMATS.find((f) => f.id === out?.format);

  fill(
    panel,
    h("h2", { tabindex: "-1" }, "Export"),
    h("p", {}, "Write the viewed version as RDF. Every correspondence keeps its confidence, matcher and provenance as RDF 1.2 annotations; with the reasoner's entailments, each inferred triple is marked attr:inferred. Reading the export back gives the same triples and annotations. Without entailments, their content digest is that of the version, unless a merge or an undo has brought together what two versions say about one triple."),
    h("p", { class: "small muted" }, "A version keeps an annotation with its triple, and the history counts the two as one. In RDF an annotation is triples of its own, one for the triple that it is about and one for each thing that it says, so a text has more triples."),
    h("p", { class: "small" }, "JSON-LD 1.1 cannot write RDF 1.2 annotations. Try the original clinic version without entailments, or use TriG to keep annotations and named graphs. RDF/XML writes only the default graph."),
    h(
      "div",
      { class: "box row" },
      h("label", { for: "export-format" }, "Format "),
      choice("export-format", FORMATS.map((f) => [f.id, f.name]), out?.format),
      h("label", {}, h("input", { type: "checkbox", ...kept("export-inferred"), checked: chosen.get("export-inferred") ?? out?.inferred ?? false }), " with the reasoner's entailments"),
      button(`Export version ${rec.version}`, () => act(async () => {
        S.exported = null;
        const result = await request("exportText", rec.version, $("export-format").value, $("export-inferred").checked);
        S.exported = { ...result, version: rec.version };
        return `${plural(result.triples, "triple")} written, ${fmt(result.data.length)} characters in ${ms(result.ms)}.`;
      }), { class: "act primary", id: "run-export" }),
    ),
    h("div", { class: "box" },
      h("h3", {}, "Import RDF"),
      h("label", { for: "import-text" }, "Paste a document to add to the branch head as one commit. Blank nodes are new."),
      h("textarea", { id: "import-text", rows: "5", spellcheck: "false", oninput: (e) => { S.importing = e.target.value; } }, S.importing),
      h("div", { class: "row" },
        h("label", { for: "import-format" }, "Import format"),
        choice("import-format", FORMATS.map((f) => [f.id, f.name]), "turtle"),
        button(`Import on ${S.branch}`, () => act(async () => {
          const added = await request("importText", S.branch, $("import-text").value, $("import-format").value);
          return `${committed(added)}${added.dropped_count ? ` · ${plural(added.dropped_count, "statement")} left out` : ""}`;
        }), { id: "run-import" }),
      ),
      rec.dropped_count ? leftOut(rec) : null,
    ),
    out
      ? h(
        "div",
        { class: "box" },
        h("h3", {}, `Version ${out.version} as ${format.name}${out.inferred ? " with entailments" : ""}`),
        h("div", { class: "stats" }, stat(fmt(out.triples), "triples written"), stat(fmt(out.kept), out.inferred ? "triples kept, with the entailments" : "triples kept by the version"), stat(fmt(out.data.length), "characters"), stat(fmt(out.provenance), "provenance annotations"), stat(fmt(out.marked), "triples marked inferred"), stat(ms(out.ms), "time")),
        download("save-export", `studio-${out.version.replace(":", "-")}${out.inferred ? "-closure" : ""}.${format.ending}`, out.data, format.type),
        h("label", { for: "export-text", class: "sr" }, "Exported text"),
        h("textarea", { id: "export-text", rows: "18", readonly: true, spellcheck: "false" }, out.data.length > 400000 ? `${out.data.slice(0, 400000)}\n… (download for the rest)` : out.data),
      )
      : null,
  );
}

// ---------------------------------------------------------------- history

function chart(timeline) {
  const W = 640;
  const H = 150;
  const pad = 28;
  const max = Math.max(1, ...timeline.map((t) => Math.max(t.unsatisfiable, t.violations)));
  const x = (i) => pad + (timeline.length > 1 ? (i * (W - 2 * pad)) / (timeline.length - 1) : 0);
  const y = (v) => H - pad - (v / max) * (H - 2 * pad);
  const ns = "http://www.w3.org/2000/svg";
  const el = (tag, attrs, text) => {
    const e = document.createElementNS(ns, tag);
    for (const [k, v] of Object.entries(attrs)) e.setAttribute(k, v);
    if (text !== undefined) e.textContent = text;
    return e;
  };
  const svg = el("svg", { class: "chart", viewBox: `0 0 ${W} ${H}`, role: "img", "aria-label": "Unsatisfiable classes and SHACL violations of every version, in creation order" });
  svg.append(el("line", { class: "axis", x1: pad, y1: H - pad, x2: W - pad, y2: H - pad }), el("text", { x: 2, y: pad }, fmt(max)), el("text", { x: 2, y: H - pad }, "0"));
  for (const key of ["unsat", "violations"]) {
    const value = (t) => (key === "unsat" ? t.unsatisfiable : t.violations);
    svg.append(el("polyline", { class: key, points: timeline.map((t, i) => `${x(i)},${y(value(t))}`).join(" ") }));
    timeline.forEach((t, i) => svg.append(el("circle", { class: `dot-${key}`, cx: x(i), cy: y(value(t)), r: 3 }, undefined)));
  }
  timeline.forEach((t, i) => svg.append(el("text", { x: x(i) - 8, y: H - 10 }, String(i + 1))));
  return svg;
}

/** A difference is shown up to this many changes until somebody asks for all of them. */
const CHANGES = 1000;

function renderHistory(panel) {
  const timeline = studio.timeline();
  const diff = S.diff;
  const cut = diff && !diff.all && diff.changes.length > CHANGES;
  const versions = studio.order.map((v) => [v, `${v} · ${studio.record(v).message}`]);
  panel.replaceChildren(
    h("h2", { tabindex: "-1" }, "History"),
    h("p", {}, "Every commit of the session, on every branch, with the figures of its indexes and how each index got there: a build, an incremental update or a rebuild (with the reason). A triple and the annotation that is kept with it count as one."),
    h("div", { class: "box" }, chart(timeline), h("div", { class: "legend" }, h("span", { class: "unsat" }, h("i"), "unsatisfiable classes"), h("span", { class: "violations" }, h("i"), "SHACL violations"))),
    h("div", { class: "box scroll" }, table("Commits", ["#", "Version", "Branch", "Commit", "Triples kept", "Corresp.", "±", "Unsat.", "Violations", "Warnings", "Reasoner", "Validator", "Alignment query", ""], timeline.map((t, i) => ({
      class: t.version === S.version ? "current" : null,
      cells: [
        String(i + 1), t.version, t.branch, t.message, fmt(t.triples), fmt(t.correspondences), `+${fmt(t.added)} −${fmt(t.removed)}`, fmt(t.unsatisfiable), fmt(t.violations), fmt(t.warnings),
        [chip(t.reasoner.mode, t.reasoner.mode), " ", ms(t.reasoner.ms)],
        [chip(t.validator.mode, t.validator.mode), " ", ms(t.validator.ms)],
        [chip(t.alignment.mode, t.alignment.mode), " ", ms(t.alignment.ms)],
        button("View", () => act(() => { S.version = t.version; return `Viewing version ${t.version}.`; }), { id: `view-version-${t.version}`, "aria-label": `View version ${t.version}` }),
      ],
    })), [0, 4, 5, 7, 8, 9])),
    h(
      "div",
      { class: "box" },
      h("h3", {}, "Triple changes between two versions"),
      h("div", { class: "row" },
        h("label", { for: "diff-old" }, "From "),
        choice("diff-old", versions, diff?.old ?? viewed().parentVersion),
        h("label", { for: "diff-new" }, " to "),
        choice("diff-new", versions, diff?.new ?? S.version),
        button("Compare", () => act(async () => {
          const old = $("diff-old").value;
          const now = $("diff-new").value;
          S.diff = { old, new: now, changes: await studio.diff(old, now) };
          return `${plural(S.diff.changes.length, "triple change")} from ${old} to ${now}.`;
        }), { id: "diff", "data-list": "difference" }),
        cut ? button(`Show all ${plural(diff.changes.length, "change")}`, () => act(() => {
          diff.all = true;
          return `All ${plural(diff.changes.length, "triple change")} from ${diff.old} to ${diff.new} are shown.`;
        }), { id: "diff-all", "data-list": "difference" }) : null,
      ),
      diff
        ? h("div", { class: "scroll" }, table(`${plural(diff.changes.length, "change")} from ${diff.old} to ${diff.new}${cut ? `, the first ${fmt(CHANGES)} shown` : ""}`, ["Change", "Subject", "Predicate", "Object", "Annotations"], diff.changes.slice(0, cut ? CHANGES : undefined).map((c) => {
          const [subject, predicate, object] = c.triple;
          const version = c.kind === "removed" ? diff.old : diff.new;
          return [
            chip(c.kind, c.kind), term(subject, version), h("span", { class: "mono" }, keyText(predicate, studio.prefixes)), term(object, version),
            c.kind === "annotated" ? [record({ attrs: c.before }, diff.old), " → ", record({ attrs: c.after }, diff.new)] : record(c.after ?? c.before ? { attrs: c.after ?? c.before } : null, version),
          ];
        })))
        : null,
    ),
  );
}

// ---------------------------------------------------------------- views and routing

const RENDER = {
  sources: renderSources,
  alignment: renderAlignment,
  reasoning: renderReasoning,
  repair: renderRepair,
  validation: renderValidation,
  curators: renderCurators,
  query: renderQuery,
  export: renderExport,
  history: renderHistory,
};

/** The control of a panel that has the focus, as far as a new panel can have it too: its ID, its place
 * in its list, what is marked in it, and how far the frame around it is scrolled. */
function focusIn(panel) {
  const e = document.activeElement;
  if (e === panel || !panel.contains(e)) return null;
  const { list } = e.dataset;
  const frame = e.closest(FRAMES);
  return {
    id: e.id,
    list,
    place: list ? [...panel.querySelectorAll(`[data-list="${list}"]`)].indexOf(e) : -1,
    marked: e.matches("textarea, input[type=search]") ? [e.selectionStart, e.selectionEnd] : null,
    scrolled: frame ? [frame.scrollLeft, frame.scrollTop] : null,
  };
}

/** Gives the focus back: to the same control, to the one that took its place in its list, or else to
 * the heading of the panel. */
function refocus(panel, { id, list, place, marked, scrolled }) {
  const usable = (e) => (e && !e.disabled ? e : null);
  const same = id ? usable(panel.querySelector(`#${CSS.escape(id)}`)) : null;
  const others = list ? [...panel.querySelectorAll(`[data-list="${list}"]`)].filter(usable) : [];
  const next = same ?? others[Math.min(place, others.length - 1)] ?? panel.querySelector("h2");
  if (scrolled) next.closest(FRAMES)?.scrollTo(...scrolled);
  next.focus();
  if (same && marked) same.setSelectionRange(...marked);
}

/** Draws a part of the page. If it cannot be drawn, it says why in its place, and the other parts are not
 * concerned: a version is there, whatever becomes of one of its figures. */
function draw(paint, failed) {
  try {
    paint();
  } catch (e) {
    console.error(e);
    failed(`This cannot be shown: ${describeError(e)}`);
  }
}

function render() {
  if (!studio) return;
  if (!studio.versions.has(S.version)) S.version = studio.branches.get(S.branch);
  renderBar();
  draw(renderKpis, (why) => $("kpis").replaceChildren(h("div", {}, h("dt", {}, "Key figures"), h("dd", {}, "–", h("small", {}, why)))));
  const panel = $(S.view);
  const focused = focusIn(panel);
  draw(() => RENDER[S.view](panel), (why) => panel.replaceChildren(h("h2", { tabindex: "-1" }, $(`tab-${S.view}`).textContent), h("p", {}, why)));
  watchFrames(panel);
  if (focused) refocus(panel, focused);
}

function show(view, focusTab = false) {
  const inside = $(S.view).contains(document.activeElement);
  S.view = view;
  for (const tab of document.querySelectorAll("#views [role=tab]")) {
    const on = tab.dataset.view === view;
    tab.setAttribute("aria-selected", String(on));
    tab.tabIndex = on ? 0 : -1;
    if (on && focusTab) tab.focus();
  }
  for (const v of VIEWS) $(v).hidden = v !== view;
  if (location.hash !== `#${view}`) history.replaceState(null, "", `#${view}`);
  render();
  if (inside && !focusTab) $(view).querySelector("h2").focus();
}

function setupTabs() {
  const tabs = [...document.querySelectorAll("#views [role=tab]")];
  for (const tab of tabs) tab.addEventListener("click", () => show(tab.dataset.view));
  $("views").addEventListener("keydown", (e) => {
    const i = tabs.findIndex((t) => t.dataset.view === S.view);
    const next = { ArrowRight: i + 1, ArrowLeft: i - 1, Home: 0, End: tabs.length - 1 }[e.key];
    if (next === undefined) return;
    e.preventDefault();
    show(tabs[(next + tabs.length) % tabs.length].dataset.view, true);
  });
  window.addEventListener("hashchange", () => {
    const view = location.hash.slice(1);
    if (VIEWS.includes(view) && view !== S.view) show(view);
  });
  $("branch").addEventListener("change", (e) => {
    S.branch = e.target.value;
    S.version = studio.branches.get(S.branch);
    render();
  });
  $("version").addEventListener("change", (e) => {
    S.version = e.target.value;
    render();
  });
}

$("stop").onclick = async () => {
  const stop = $("stop");
  if (stop.hidden) return;
  end(cancelled);
  $("studio").setAttribute("aria-busy", "true");
  stop.disabled = true;
  stop.textContent = "Restoring history…";
  delete stop.dataset.running;
  setStatus("Stopped. Restoring the history…");
  try {
    await start();
    showProblems([]);
    render();
    setStatus("Stopped. The history has been restored.");
    stop.hidden = true;
    stop.textContent = "Stop computation";
    $("studio").inert = false;
    $(`tab-${S.view}`).focus();
  } catch (e) {
    end(cancelled);
    report(e);
    setStatus("The history could not be restored.");
    stop.textContent = "Retry restoring history";
  }
  stop.disabled = false;
  if (!stop.hidden) stop.focus();
  $("studio").setAttribute("aria-busy", "false");
};

async function main() {
  const engine = $("engine");
  try {
    setStatus("Reading the bundled data…");
    bundle = await Studio.readBundle(async (name) => {
      const response = await fetch(new URL(`data/${name}`, import.meta.url));
      if (!response.ok) throw new Error(`data/${name}: HTTP ${response.status}`);
      return response.text();
    });
    await start();
    engine.textContent = `engine ${studio.info.version}, loaded in ${ms(studio.info.engineMs)}`;
    engine.classList.add("ready");
    S.version = studio.branches.get(MAIN);
    $("provenance").textContent = ` Data: seed ${bundle.manifest.seed}, generator version ${bundle.manifest.generator_version}.`;
    setupTabs();
    const view = location.hash.slice(1);
    $("studio").setAttribute("aria-busy", "false");
    show(VIEWS.includes(view) ? view : "sources");
    const t = (step) => studio.timings.find((x) => x.step === step)?.ms;
    setStatus(`Ready: loaded in ${ms(t("load"))}, aligned in ${ms(t("align"))}, integrated in ${ms(t("integrate"))}, reasoned in ${ms(t("reason (integrated)"))}.`);
  } catch (e) {
    engine.textContent = `the engine failed: ${e.message}`;
    engine.classList.add("failed");
    $("studio").setAttribute("aria-busy", "false");
    showProblems([describeError(e)]);
    setStatus("The Ontology Studio needs a browser with WebAssembly and BigInt support, and its data files next to the page.");
  }
}

main();
