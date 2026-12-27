// Timings of the Ontology Studio's pipeline on the bundled data, with the real WebAssembly module
// under Node.js: a fresh module instance per repetition, each step timed around its engine calls
// (performance.now()).
//
//   node scripts/bench_ontology_studio.mjs [--repetitions 7] [--wasm path] [--out build/bench-ontology-studio]
//
// After the last timed step of a repetition, the results that were timed are compared: for every
// version whose indexes a row times, the maintained reasoner, validator and standing query with fresh
// ones, among them the fresh ones that other rows time. Reasoners agree when their entailed and their
// inferred triples, their unsatisfiable classes and their inconsistencies are the same, validators when
// every result is (focus node, path, value, shape, component, severity and messages), and the standing
// query when its rows are. A difference ends the run.
//
// Writes the raw timings of every repetition as JSON to --out, once all of them are complete, and
// prints the medians as a Markdown table (docs/performance.md, "Ontology Studio (0.5)").

import assert from "node:assert/strict";
import { readFile } from "node:fs/promises";
import { load } from "../site/playground/chronograph.js";
import { ALIGNMENT_QUERY, Studio } from "../site/demo/ontology/studio.js";
import { COUNT, PATH, measured, median, readOptions, runScript, writeReport } from "./demo_bench.mjs";

const OPTIONS = {
  repetitions: [COUNT, 7],
  wasm: [PATH, "target/wasm32-unknown-unknown/wasm/chronograph_wasm.wasm"],
  out: [PATH, "build/bench-ontology-studio"],
};
const data = new URL("../site/demo/ontology/data/", import.meta.url);
const bundle = await Studio.readBundle((name) => readFile(new URL(name, data), "utf8"));

/** What an index answers, a list per question. Two answers of the reasoner or the validator are equal if
 * they have the same items, in any order. The standing query is a table: its columns say what the values
 * of a row mean, and its ORDER BY puts every row in one place. */
const ORDERED = "alignment";
const ANSWERS = {
  reasoner: (cg, index) => ({
    "entailed triples": cg.call("index_read", { index, query: "triples" }).triples,
    "inferred triples": cg.call("index_read", { index, query: "inferred" }).triples,
    "unsatisfiable classes": cg.call("index_read", { index, query: "unsatisfiable" }).classes,
    inconsistencies: cg.call("index_read", { index, query: "inconsistencies" }).inconsistencies,
  }),
  validator: (cg, index) => {
    const { conforms, results } = cg.call("index_read", { index });
    return { "validation results": results, conformance: [conforms] };
  },
  alignment: (cg, index) => {
    const { columns, rows } = cg.call("index_read", { index });
    return { "rows of the standing query": rows, columns };
  },
};

/** Compares the answers of two indexes of the same version. */
function compare(cg, what, kind, maintained, fresh) {
  const [ours, theirs] = [maintained, fresh].map((index) => ANSWERS[kind](cg, index));
  for (const question of Object.keys(ours)) {
    const [a, b] = [ours, theirs].map((answers) => answers[question].map((item) => JSON.stringify(item)));
    if (kind !== ORDERED) for (const items of [a, b]) items.sort();
    const at = a.findIndex((text, i) => text !== b[i]);
    if (a.length !== b.length || at >= 0) {
      throw new Error(`${what}: the ${kind} that followed and a fresh one differ in their ${question}: ${a.length} and ${b.length}, first ${a[at]} and ${b[at]}`);
    }
  }
}

/** The pipeline on an engine of its own, the times read from `now` (ms): the timings by step, and the
 * versions whose indexes were timed, `[name, record, indexes built there in a timed step]`. */
export function run(cg, now = () => performance.now()) {
  const t = {};
  const timed = (fn) => {
    const start = now();
    const result = fn();
    return [result, now() - start];
  };
  const studio = new Studio(cg, bundle, { now });
  studio.run();
  const step = (name) => studio.timings.find((x) => x.step === name).ms;
  t["load: parse both ontologies, the shapes and the case reports"] = step("load");
  t["reason: build on the clinic's ontology"] = step("reason (clinic)");
  t["align"] = step("align");
  t["integrate (no repair)"] = step("integrate");
  t["reason: follow the integration (index_at)"] = step("reason (integrated)");
  t["validate: follow the integration (index_at)"] = step("validate (integrated)");
  const versions = [];
  const head = studio.head("main");
  let fresh;
  [fresh, t["reason: fresh build on the integrated version"]] = timed(() => cg.call("index", { snapshot: head.snapshot, kind: "reasoner", policy: "dynamic" }));
  let freshShacl;
  [freshShacl, t["validate: fresh validation of the integrated version"]] = timed(() => cg.call("index", { snapshot: head.snapshot, kind: "shacl", shapes: studio.sources.shapes.snapshot }));
  versions.push(["the integrated version", head, { reasoner: fresh, validator: freshShacl }]);
  let repair;
  [repair, t["repair (exact, on the integrated version)"]] = timed(() => studio.computeRepair(head.version));
  const repaired = studio.applyRepair(repair);
  t["commit the repair: reasoner update"] = repaired.timing.reasoner;
  t["commit the repair: validator update"] = repaired.timing.validator;
  versions.push(["the repair", repaired, {}]);
  // One curation commit: reject a correspondence, then accept it back.
  const c = studio.candidates.find((x) => x.matcher === "label" && studio.inReference(x));
  const rejected = studio.reject(c);
  const accepted = studio.accept(c);
  for (const rec of [rejected, accepted]) {
    for (const index of ["reasoner", "validator", "alignment"]) assert.equal(rec[index].mode, "incremental", `${rec.message}: ${index}`);
  }
  t["curation commit: reasoner update (mean of a reject and an accept)"] = (rejected.timing.reasoner + accepted.timing.reasoner) / 2;
  t["curation commit: validator update"] = (rejected.timing.validator + accepted.timing.validator) / 2;
  t["curation commit: alignment standing query update"] = (rejected.timing.alignment + accepted.timing.alignment) / 2;
  let rebuilt;
  [rebuilt, t["reason: fresh build after the curation commit"]] = timed(() => cg.call("index", { snapshot: accepted.snapshot, kind: "reasoner", policy: "dynamic" }));
  versions.push(["the rejected correspondence", rejected, {}], ["the accepted correspondence", accepted, { reasoner: rebuilt }]);
  for (const who of studio.m.scenario.branches) for (const s of studio.pendingSteps(who)) studio.applyStep(who, s.index);
  let first;
  [first, t["merge alice into main (with index updates)"]] = timed(() => studio.merge("main", "alice"));
  assert.ok(first.record);
  const conflicted = studio.merge("main", "bob");
  let resolved;
  [resolved, t["resolve the conflict and merge bob (with index updates)"]] = timed(() => studio.resolve("main", "bob", conflicted.conflicts, ["ours"]));
  assert.equal(resolved.record.reasoner.unsatisfiable, 2);
  versions.push(["alice's merge", first.record, {}], ["bob's side of the conflict", studio.head("bob"), {}], ["bob's merge", resolved.record, {}]);
  const [sparql] = studio.backends().find((b) => b.id === "sparql").examples;
  let rows;
  [rows, t["SPARQL: uncoded diagnoses (property path)"]] = timed(() => studio.query("sparql", resolved.record.version, sparql.text));
  assert.ok(rows.rows.length > 0);
  let out;
  [out, t["export: Turtle with provenance"]] = timed(() => studio.exportText(resolved.record.version, "turtle"));
  assert.ok(out.data.includes("attr:provenance"));
  [out, t["export: Turtle with the entailments"]] = timed(() => studio.exportText(resolved.record.version, "turtle", true));
  return { figures: t, studio, versions };
}

/** Compares the indexes that a `run` moved to its versions with fresh ones: with those that it timed
 * where it built any there. Returns how many it compared. */
export function verify(cg, { studio, versions }) {
  const alignment = studio.backends().find((b) => b.id === "cypher").examples.find(({ text }) => text === ALIGNMENT_QUERY);
  const build = {
    reasoner: { kind: "reasoner", policy: "dynamic" },
    validator: { kind: "shacl", shapes: studio.sources.shapes.snapshot },
    alignment: { kind: "standing_query", query: ALIGNMENT_QUERY, params: alignment.params },
  };
  let compared = 0;
  for (const [what, record, fresh] of versions) {
    for (const kind of Object.keys(ANSWERS)) {
      fresh[kind] ??= cg.call("index", { snapshot: record.snapshot, ...build[kind] });
      compare(cg, what, kind, record[kind].index, fresh[kind].index);
      compared++;
    }
  }
  return compared;
}

/** One repetition on an engine of its own: the timings by step, and how many indexes were compared once
 * everything was timed. */
export function measure(cg, now) {
  const done = run(cg, now);
  return { figures: done.figures, compared: verify(cg, done) };
}


/** The script with the arguments `argv`; `once` is what a repetition does with a new engine. */
export async function main(argv, once = measure) {
  const { repetitions, wasm, out } = readOptions(argv, OPTIONS);
  const bytes = await readFile(wasm);
  const runs = [];
  let compared;
  for (let repetition = 0; repetition <= repetitions; repetition++) {
    const start = performance.now();
    const cg = await load(bytes);
    const loaded = performance.now() - start;
    const result = once(cg);
    ({ compared } = result);
    const figures = measured({ "engine: compile and instantiate": loaded, ...result.figures });
    if (repetition > 0) runs.push(figures); // the first repetition warms up
  }
  const summary = Object.keys(runs[0]).map((step) => {
    const xs = runs.map((r) => r[step]);
    return { step, median: median(xs), min: Math.min(...xs), max: Math.max(...xs) };
  });
  const report = { node: process.version, platform: `${process.platform} ${process.arch}`, repetitions, wasm, compared, runs, summary };
  const file = await writeReport(out, `node-${new Date().toISOString().replace(/[:.]/g, "-")}.json`, JSON.stringify(report, null, 1));
  console.log(`| Step | Median | Range |\n|---|---:|---:|`);
  const f = (x) => (x < 10 ? x.toFixed(2) : x.toFixed(1));
  for (const s of summary) console.log(`| ${s.step} | ${f(s.median)} ms | ${f(s.min)}–${f(s.max)} ms |`);
  console.log(`\n${repetitions} repetitions after a warm-up, ${compared} indexes compared in each, Node.js ${process.version}; raw data: ${file}`);
}

await runScript(import.meta.url, main);
