// Measures the network of the Constellation demo (site/demo/constellation) with the real WebAssembly
// module under Node.js: versions per second flat out, what a version costs when its route tables
// follow and when they are computed anew, how long it takes to open a version of the past, and the
// memory of the history that is kept. Every phase ends with a comparison with tables computed from
// scratch, outside the timed blocks.
//
//   node scripts/bench_constellation.mjs [--repetitions 5] [--seconds 60] [--wasm path] [--out build/bench-constellation]
//
// Writes the raw figures of every repetition as JSON to --out, once all of them are complete, and
// prints the medians as a Markdown table (docs/performance.md, "A version per event (0.5)"). On a
// processor with two kinds of cores, choose one: `cmd /c start /b /wait /high /affinity FFFF node
// scripts\bench_constellation.mjs` runs on the first 16 logical processors.

import assert from "node:assert/strict";
import { readFile } from "node:fs/promises";
import { load } from "../site/playground/chronograph.js";
import { APPEARS, CHANGES, Constellation, Cursor } from "../site/demo/constellation/orbits.js";
import { Network } from "../site/demo/constellation/network.js";
import { COUNT, PATH, SECONDS, measured, readOptions, runScript, writeReport } from "./demo_bench.mjs";

/** What a repetition does; the times are those of the network. */
export const WORK = {
  /** Seconds before anything but the first version is timed, and seconds flat out. */
  warmup: 20,
  seconds: 60,
  /** Events for the engine alone, and the numbers of route tables that follow them. */
  events: 20_000,
  tables: [0, 1, 2, 4, 8],
  /** Seconds in which every table is computed anew. */
  anew: 0.4,
  /** The second until which the network then runs, beyond the five minutes that it keeps, and the
   * number of versions that are opened there. */
  past: 320,
  moments: 60,
};
const OPTIONS = {
  repetitions: [COUNT, 5],
  seconds: [SECONDS, WORK.seconds],
  wasm: [PATH, "target/wasm32-unknown-unknown/wasm/chronograph_wasm.wasm"],
  out: [PATH, "build/bench-constellation"],
};
const OPS = { [APPEARS]: "add_edge", [CHANGES]: "set_weight" };

const earth = JSON.parse(await readFile(new URL("../site/demo/constellation/earth.json", import.meta.url), "utf8"));
const net = new Constellation(earth.cities);
const now = () => performance.now();
const median = (values) => [...values].sort((x, y) => x - y)[values.length >> 1];
const city = (name) => earth.cities.findIndex(([n]) => n === name);

/** Advances the network by `span` seconds of its time and returns what that took (ms). */
function run(network, span) {
  network.playing = true;
  const start = now();
  network.tick((1000 * span) / network.speed, Infinity);
  return now() - start;
}

/** One repetition on an engine of its own: the figures by name. */
export function measure(cg, work = WORK) {
  const figures = {};
  const targets = ["London", "New York", "Singapore", "Mumbai", "Cairo", "Sydney", "São Paulo", "Johannesburg"].map(city);
  let start = now();
  const network = new Network(cg, net, { source: city("Tokyo"), targets });
  figures["first version and its route table, ms"] = now() - start;

  // Flat out, once the engine is warm: with the orbits, and the engine's share alone.
  run(network, work.warmup);
  network.stats.perVersion = 0; // a moving average, which must not hold the warm-up
  let versions = network.versions;
  const ms = run(network, work.seconds);
  figures["the network flat out, versions per second"] = (1000 * (network.versions - versions)) / ms;
  figures["the same, µs of the engine per version"] = network.stats.perVersion;

  // The engine alone, for one to eight route tables that follow the same events.
  const events = [];
  for (const cursor = new Cursor(net, 80); events.length < work.events; ) events.push(...cursor.next());
  const commits = events.map(({ time, kind, a, b, latency }) => {
    const [u, v] = [net.ids[a], net.ids[b]];
    return { edits: [OPS[kind] ? { op: OPS[kind], u, v, weight: latency } : { op: "remove_edge", u, v }], timestamp: time };
  });
  const base = cg.call("create", {
    directed: false,
    digest: false,
    edits: [...net.ids.map((id) => ({ op: "add_node", id })), ...net.links(80).map(([a, b, weight]) => ({ op: "add_edge", u: net.ids[a], v: net.ids[b], weight }))],
  }).snapshot;
  for (const tables of work.tables) {
    const sources = [city("Tokyo"), ...targets].slice(0, tables).map((c) => earth.cities[c][0]);
    let indexes = sources.map((source) => cg.call("index", { snapshot: base, kind: "shortest_paths", source, policy: "dynamic" }).index);
    let head = cg.call("commit", { parent: base, digest: false }).snapshot;
    start = now();
    for (let i = 0; i < commits.length; i += 1000) {
      const reply = cg.call("advance", { parent: head, commits: commits.slice(i, i + 1000), indexes, digest: false });
      cg.release([head], indexes);
      [head, indexes] = [reply.snapshot, reply.indexes.map((x) => x.index)];
    }
    figures[`advance with ${tables} route tables, µs per version`] = (1000 * (now() - start)) / commits.length;
    for (const [i, source] of sources.entries()) {
      const { index } = cg.call("index", { snapshot: head, kind: "shortest_paths", source });
      assert.deepEqual(cg.call("paths_changes", { index, other: indexes[i] }), []);
      cg.release([], [index]);
    }
    cg.release([head], indexes);
  }
  // The same for one table with a request for every commit, every move and every release.
  let index = cg.call("index", { snapshot: base, kind: "shortest_paths", source: "Tokyo", policy: "dynamic" }).index;
  let head = cg.call("commit", { parent: base, digest: false }).snapshot;
  start = now();
  for (const { edits, timestamp } of commits) {
    const { snapshot } = cg.call("commit", { parent: head, edits, timestamp, digest: false });
    const moved = cg.call("index_at", { index, snapshot }).index;
    cg.release([head], [index]);
    [head, index] = [snapshot, moved];
  }
  figures["one route table with three requests per version, µs per version"] = (1000 * (now() - start)) / commits.length;
  cg.release([base, head], [index]);

  // Every table anew.
  network.setMode("recompute");
  versions = network.versions;
  run(network, work.anew);
  figures["every table computed anew, µs per version"] = network.stats.perVersion;
  network.setMode("follow");
  assert.equal(network.check(), 0);

  // The whole window of five minutes, then moments anywhere in it.
  run(network, work.past - network.clock / 1e6);
  figures["versions kept in five minutes"] = network.kept;
  figures["memory of the engine then, MB"] = cg.memoryBytes / 1e6;
  const [opened, shown] = [[], []];
  for (let i = 0; i < work.moments; i++) {
    network.seek(network.main.oldest + ((i * 0.6180339887) % 1) * (network.main.time - network.main.oldest));
    start = now();
    network.table();
    shown.push(now() - start);
    opened.push(network.view.opened);
  }
  figures[`open a version of the past, ms (median of ${work.moments})`] = median(opened);
  figures[`the same, slowest of ${work.moments}`] = Math.max(...opened);
  figures[`open it and compute its routes, ms (median of ${work.moments})`] = median(shown);
  assert.equal(network.check(), 0);
  network.close();
  assert.deepEqual(cg.call("handles"), { snapshots: 0, indexes: 0 });
  return { figures };
}

/** The script with the arguments `argv`; `once` is what a repetition does with a new engine. */
export async function main(argv, once = measure) {
  const { repetitions, seconds, wasm, out } = readOptions(argv, OPTIONS);
  const bytes = await readFile(wasm);
  const runs = [];
  for (let repetition = 1; repetition <= repetitions; repetition++) {
    const { figures } = once(await load(bytes), { ...WORK, seconds });
    runs.push(measured(figures));
    console.error(`repetition ${repetition} of ${repetitions}: ${Math.round(figures["the network flat out, versions per second"])} versions per second`);
  }
  const file = await writeReport(out, "runs.json", `${JSON.stringify({ node: process.version, seconds, runs }, null, 2)}\n`);
  const show = (x) => (x >= 1000 ? Math.round(x).toLocaleString("en-US") : x >= 100 ? x.toFixed(0) : x.toFixed(2));
  console.log(`| Figure | Median of ${repetitions} | Range |\n|---|---:|---:|`);
  for (const name of Object.keys(runs[0])) {
    const values = runs.map((r) => r[name]);
    console.log(`| ${name} | ${show(median(values))} | ${show(Math.min(...values))}–${show(Math.max(...values))} |`);
  }
  console.log(`\nNode.js ${process.version}; raw data: ${file}`);
}

await runScript(import.meta.url, main);
