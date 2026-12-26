// Timings of the Ontology Studio's pipeline on the bundled data, with the real WebAssembly module
// under Node.js: a fresh module instance per repetition, each step timed around its engine calls
// (performance.now()), results checked against fresh computations outside the timed blocks.
//
//   node scripts/bench_ontology_studio.mjs [--repetitions 7] [--wasm path] [--out build/bench-ontology-studio]
//
// Writes the raw timings of every repetition as JSON to --out, once all of them are complete, and
// prints the medians as a Markdown table (docs/performance.md, "Ontology Studio (0.5)").

import assert from "node:assert/strict";
import { readFile } from "node:fs/promises";
import { load } from "../site/playground/chronograph.js";
import { Studio } from "../site/demo/ontology/studio.js";
import { COUNT, PATH, measured, readOptions, runScript, writeReport } from "./demo_bench.mjs";

const OPTIONS = {
  repetitions: [COUNT, 7],
  wasm: [PATH, "target/wasm32-unknown-unknown/wasm/chronograph_wasm.wasm"],
  out: [PATH, "build/bench-ontology-studio"],
};
const data = new URL("../site/demo/ontology/data/", import.meta.url);
const bundle = await Studio.readBundle((name) => readFile(new URL(name, data), "utf8"));
const now = () => performance.now();
const timed = (fn) => {
  const t0 = now();
  const result = fn();
  return [result, now() - t0];
};

/** One repetition on an engine of its own: the timings by step. */
export function measure(cg) {
  const t = {};
  const studio = new Studio(cg, bundle);
  studio.run();
  const step = (name) => studio.timings.find((x) => x.step === name).ms;
  t["load: parse both ontologies, the shapes and the case reports"] = step("load");
  t["reason: build on the clinic's ontology"] = step("reason (clinic)");
  t["align"] = step("align");
  t["integrate (no repair)"] = step("integrate");
  t["reason: follow the integration (index_at)"] = step("reason (integrated)");
  t["validate: follow the integration (index_at)"] = step("validate (integrated)");
  const head = studio.head("main");
  let fresh;
  [fresh, t["reason: fresh build on the integrated version"]] = timed(() => cg.call("index", { snapshot: head.snapshot, kind: "reasoner", policy: "dynamic" }));
  assert.equal(fresh.triples, head.reasoner.triples);
  let freshShacl;
  [freshShacl, t["validate: fresh validation of the integrated version"]] = timed(() => cg.call("index", { snapshot: head.snapshot, kind: "shacl", shapes: studio.sources.shapes.snapshot }));
  assert.equal(freshShacl.results, head.validator.results);
  cg.release([], [fresh.index, freshShacl.index]);
  let repair;
  [repair, t["repair (exact, on the integrated version)"]] = timed(() => studio.computeRepair(head.version));
  const repaired = studio.applyRepair(repair);
  t["commit the repair: reasoner update"] = repaired.timing.reasoner;
  t["commit the repair: validator update"] = repaired.timing.validator;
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
  cg.release([], [rebuilt.index]);
  assert.ok(studio.checkReasoner(accepted.version).equal, "incremental equals fresh");
  for (const who of studio.m.scenario.branches) for (const s of studio.pendingSteps(who)) studio.applyStep(who, s.index);
  let first;
  [first, t["merge alice into main (with index updates)"]] = timed(() => studio.merge("main", "alice"));
  assert.ok(first.record);
  const conflicted = studio.merge("main", "bob");
  let resolved;
  [resolved, t["resolve the conflict and merge bob (with index updates)"]] = timed(() => studio.resolve("main", "bob", conflicted.conflicts, ["ours"]));
  assert.equal(resolved.record.reasoner.unsatisfiable, 2);
  const [sparql] = studio.backends().find((b) => b.id === "sparql").examples;
  let rows;
  [rows, t["SPARQL: uncoded diagnoses (property path)"]] = timed(() => studio.query("sparql", resolved.record.version, sparql.text));
  assert.ok(rows.rows.length > 0);
  let out;
  [out, t["export: Turtle with provenance"]] = timed(() => studio.exportText(resolved.record.version, "turtle"));
  assert.ok(out.data.includes("attr:provenance"));
  [out, t["export: Turtle with the entailments"]] = timed(() => studio.exportText(resolved.record.version, "turtle", true));
  return { figures: t };
}

const median = (xs) => {
  const s = [...xs].sort((a, b) => a - b);
  return s.length % 2 ? s[(s.length - 1) / 2] : (s[s.length / 2 - 1] + s[s.length / 2]) / 2;
};

/** The script with the arguments `argv`; `once` is what a repetition does with a new engine. */
export async function main(argv, once = measure) {
  const { repetitions, wasm, out } = readOptions(argv, OPTIONS);
  const bytes = await readFile(wasm);
  const runs = [];
  for (let repetition = 0; repetition <= repetitions; repetition++) {
    const [cg, loaded] = await (async () => {
      const t0 = now();
      const instance = await load(bytes);
      return [instance, now() - t0];
    })();
    const figures = measured({ "engine: compile and instantiate": loaded, ...once(cg).figures });
    if (repetition > 0) runs.push(figures); // the first repetition warms up
  }
  const summary = Object.keys(runs[0]).map((step) => {
    const xs = runs.map((r) => r[step]);
    return { step, median: median(xs), min: Math.min(...xs), max: Math.max(...xs) };
  });
  const report = { node: process.version, platform: `${process.platform} ${process.arch}`, repetitions, wasm, runs, summary };
  const file = await writeReport(out, `node-${new Date().toISOString().replace(/[:.]/g, "-")}.json`, JSON.stringify(report, null, 1));
  console.log(`| Step | Median | Range |\n|---|---:|---:|`);
  const f = (x) => (x < 10 ? x.toFixed(2) : x.toFixed(1));
  for (const s of summary) console.log(`| ${s.step} | ${f(s.median)} ms | ${f(s.min)}–${f(s.max)} ms |`);
  console.log(`\n${repetitions} repetitions after a warm-up, Node.js ${process.version}; raw data: ${file}`);
}

await runScript(import.meta.url, main);
