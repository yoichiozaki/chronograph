// Timings of the Ontology Studio's pipeline on the bundled data, with the real WebAssembly module
// under Node.js: a fresh module instance per repetition, each step timed around its engine calls
// (performance.now()), results checked against fresh computations outside the timed blocks.
//
//   node scripts/bench_ontology_studio.mjs [--repetitions 7] [--wasm path] [--out build/bench-ontology-studio]
//
// Writes the raw timings of every repetition as JSON to --out and prints the medians as a
// Markdown table (docs/performance.md, "Ontology Studio (0.5)").

import assert from "node:assert/strict";
import { mkdir, readFile, writeFile } from "node:fs/promises";
import { join } from "node:path";
import { load } from "../site/playground/chronograph.js";
import { Studio } from "../site/demo/ontology/studio.js";

const args = process.argv.slice(2);
const option = (name, fallback) => {
  const i = args.indexOf(`--${name}`);
  return i >= 0 ? args[i + 1] : fallback;
};
const repetitions = Number(option("repetitions", "7"));
const wasmPath = option("wasm", "target/wasm32-unknown-unknown/wasm/chronograph_wasm.wasm");
const outDir = option("out", "build/bench-ontology-studio");
const data = new URL("../site/demo/ontology/data/", import.meta.url);
const bytes = await readFile(wasmPath);
const bundle = await Studio.readBundle((name) => readFile(new URL(name, data), "utf8"));
const now = () => performance.now();
const timed = (fn) => {
  const t0 = now();
  const result = fn();
  return [result, now() - t0];
};

const runs = [];
for (let rep = 0; rep < repetitions + 1; rep++) {
  const t = {};
  let cg;
  [cg, t["engine: compile and instantiate"]] = await (async () => {
    const t0 = now();
    const instance = await load(bytes);
    return [instance, now() - t0];
  })();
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
  if (rep > 0) runs.push(t); // the first repetition warms up
}

const median = (xs) => {
  const s = [...xs].sort((a, b) => a - b);
  return s.length % 2 ? s[(s.length - 1) / 2] : (s[s.length / 2 - 1] + s[s.length / 2]) / 2;
};
const keys = Object.keys(runs[0]);
const summary = keys.map((k) => {
  const xs = runs.map((r) => r[k]);
  return { step: k, median: median(xs), min: Math.min(...xs), max: Math.max(...xs) };
});
await mkdir(outDir, { recursive: true });
const file = join(outDir, `node-${new Date().toISOString().replace(/[:.]/g, "-")}.json`);
await writeFile(file, JSON.stringify({ node: process.version, platform: `${process.platform} ${process.arch}`, repetitions, wasm: wasmPath, runs, summary }, null, 1));
console.log(`| Step | Median | Range |\n|---|---:|---:|`);
const f = (x) => (x < 10 ? x.toFixed(2) : x.toFixed(1));
for (const s of summary) console.log(`| ${s.step} | ${f(s.median)} ms | ${f(s.min)}–${f(s.max)} ms |`);
console.log(`\n${repetitions} repetitions after a warm-up, Node.js ${process.version}; raw data: ${file}`);
