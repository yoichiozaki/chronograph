// Ontology Studio: the only owner of the engine and its handles.
// SPDX-License-Identifier: MIT OR Apache-2.0

import { load } from "../../playground/chronograph.js";
import { Studio, pack, unpack } from "./studio.js";

let studio;

// Only these actions belong to the session. In particular never repeat a long query or
// search for a repair on restart: applying a repair already says which axioms to remove.
const recorded = new Set(["align", "accept", "reject", "applyRepair", "applyStep", "merge", "resolve", "undo", "update", "importText", "startWatch", "stopWatch"]);
const reads = new Set(["about", "ask", "forget", "explainClass", "explainInconsistency", "explainFact", "checkReasoner", "computeRepair", "reportTurtle", "queryHistory", "exportText", "diff", "query", "holds"]);

function run(method, args) {
  if (method === "handles") return studio.cg.call("handles");
  if (method === "watched") return studio.cg.call("index_read", { index: studio.watch.index.index });
  if (!recorded.has(method) && !reads.has(method)) throw new Error(`Unknown action: ${method}`);
  if (method === "resolve") {
    // Handles belong to this worker, not to the worker that reported the conflict.
    const merge = args[0];
    return studio.resolve({ ...merge, ours: studio.record(merge.ours.version), theirs: studio.record(merge.theirs.version) }, args[1]);
  }
  return studio[method](...args);
}

async function start({ bundle, journal }) {
  const before = performance.now();
  const cg = await load(new URL("../../playground/chronograph.wasm", import.meta.url));
  const engineMs = performance.now() - before;
  studio = new Studio(cg, bundle);
  studio.timings.push({ step: "engine (fetch, compile and instantiate)", ms: engineMs });
  for (const [, label, step] of studio.steps()) {
    postMessage({ progress: `${label}…` });
    step();
  }
  if (journal.length) postMessage({ progress: "Restoring the history…" });
  for (const { method, args, discarded, versions } of journal) {
    // Scratch snapshots also consumed version IDs in this lineage. Reserve those IDs
    // without materializing the closure or running the repair again.
    for (let i = 0; i < discarded; i++) cg.release([cg.commit(studio.head().snapshot).snapshot]);
    const first = studio.order.length;
    if (method) run(method, args);
    if (studio.order.length !== first + versions.length || versions.some((v, i) => studio.order[first + i] !== v)) {
      throw new Error("Could not restore the recorded versions");
    }
  }
  return {
    engineMs, version: cg.version().version,
    sources: { clinic: studio.sourceStats("clinic"), registry: studio.sourceStats("registry") },
    cases: studio.caseStats(), shapes: studio.shapeStats(), rules: studio.ruleTable(),
    backends: studio.backends().map(({ id, label, examples, enabled, unavailable }) => ({ id, label, examples, enabled, unavailable })),
  };
}

// A display failure must not hide a published commit or the other panels.
function read(fn) {
  try {
    return fn();
  } catch (e) {
    return new Error(e.details ? `${e.name}: ${e.message}` : e.message);
  }
}

// Send the figures of each immutable version once. The page can filter its tables,
// switch tabs and look up names without waiting for the engine.
function display(version) {
  const rec = studio.record(version);
  const beside = read(() => studio.beside(version));
  const held = beside instanceof Error ? beside : read(() => studio.alignmentOf(version, beside));
  return {
    ...rec, names: read(() => studio.names(version)), beside, held,
    evaluation: held instanceof Error ? held : read(() => studio.evaluate(version, held)),
    validation: read(() => studio.validation(version)),
    reasoning: read(() => studio.reasoning(version)),
    effect: rec.mergeOf ? read(() => studio.mergeEffect(version)) : null,
  };
}

const failure = (e) => ({ message: e.message, details: e.details });

onmessage = async ({ data }) => {
  const { id, method, args } = unpack(data);
  const first = studio?.order.length ?? 0;
  const before = studio?.discarded ?? 0;
  let result, error;
  try {
    if (method === "start") result = await start(args[0]);
    else {
      postMessage({ running: method });
      result = run(method, args);
      if (method === "merge" && result.conflicts) {
        result.base = studio.base(result);
        result.said = [result.base, result.ours, result.theirs].map((rec) => rec && studio.said(rec.version, result.conflicts));
      }
    }
  } catch (e) {
    error = failure(e);
  }
  if (!studio || (method === "start" && error)) return postMessage(pack({ id, error }));
  const versions = studio.order.slice(first);
  const discarded = studio.discarded - before;
  const record = !error && recorded.has(method) && (method !== "merge" || result.record);
  const changes = {};
  if (method === "start" || method === "align") {
    const { candidates, candidateEvaluation, alignOptions } = studio;
    Object.assign(changes, { candidates, candidateEvaluation, alignOptions });
  }
  if (method === "start" || record || versions.length) {
    const { watch, stopped } = studio;
    Object.assign(changes, { watch, stopped: stopped && { ...stopped, error: failure(stopped.error) } });
  }
  changes.timings = studio.timings;
  const entry = record || discarded ? { method: record ? method : null, args: record ? args : [], discarded, versions } : null;
  postMessage(pack({ id, result, error, changes, records: versions.map(display), entry }));
};
