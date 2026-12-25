// Measures the network of the Constellation demo (site/demo/constellation) with the real WebAssembly
// module under Node.js: versions per second flat out, what a version costs when its route tables
// follow and when they are computed anew, how long it takes to open a version of the past, and the
// memory of the history that is kept. Every phase ends with a comparison with tables computed from
// scratch, outside the timed blocks.
//
//   node scripts/bench_constellation.mjs [--repetitions 5] [--seconds 60] [--wasm path] [--out build/bench-constellation]
//
// Writes the raw figures of every repetition as JSON to --out and prints the medians as a Markdown
// table (docs/performance.md, "A version per event (0.5)"). On a processor with two kinds of cores,
// choose one: `cmd /c start /b /wait /high /affinity FFFF node scripts\bench_constellation.mjs` runs
// on the first 16 logical processors.

import assert from "node:assert/strict";
import { mkdir, readFile, writeFile } from "node:fs/promises";
import { join } from "node:path";
import { load } from "../site/playground/chronograph.js";
import { APPEARS, CHANGES, Constellation, Cursor } from "../site/demo/constellation/orbits.js";
import { Network } from "../site/demo/constellation/network.js";

const args = process.argv.slice(2);
const option = (name, fallback) => {
  const i = args.indexOf(`--${name}`);
  return i >= 0 ? args[i + 1] : fallback;
};
const repetitions = Number(option("repetitions", "5"));
const seconds = Number(option("seconds", "60"));
const bytes = await readFile(option("wasm", "target/wasm32-unknown-unknown/wasm/chronograph_wasm.wasm"));
const outDir = option("out", "build/bench-constellation");
const earth = JSON.parse(await readFile(new URL("../site/demo/constellation/earth.json", import.meta.url), "utf8"));
const net = new Constellation(earth.cities);
const now = () => performance.now();
const median = (values) => [...values].sort((x, y) => x - y)[values.length >> 1];
const city = (name) => earth.cities.findIndex(([n]) => n === name);
const OPS = { [APPEARS]: "add_edge", [CHANGES]: "set_weight" };

/** Advances the network by `span` seconds of its time and returns what that took (ms). */
function run(network, span) {
  network.playing = true;
  const start = now();
  network.tick((1000 * span) / network.speed, Infinity);
  return now() - start;
}

const runs = [];
for (let repetition = 0; repetition < repetitions; repetition++) {
  const figures = {};
  const cg = await load(bytes);
  const targets = ["London", "New York", "Singapore", "Mumbai", "Cairo", "Sydney", "São Paulo", "Johannesburg"].map(city);
  let start = now();
  const network = new Network(cg, net, { source: city("Tokyo"), targets });
  figures["first version and its route table, ms"] = now() - start;

  // Flat out, once the engine is warm: with the orbits, and the engine's share alone.
  run(network, 20);
  let versions = network.versions;
  const ms = run(network, seconds);
  figures["the network flat out, versions per second"] = (1000 * (network.versions - versions)) / ms;
  figures["the same, µs of the engine per version"] = network.stats.perVersion;

  // The engine alone, for one to eight route tables that follow the same events.
  const events = [];
  for (const cursor = new Cursor(net, 80); events.length < 20_000; ) events.push(...cursor.next());
  const commits = events.map(({ time, kind, a, b, latency }) => {
    const [u, v] = [net.ids[a], net.ids[b]];
    return { edits: [OPS[kind] ? { op: OPS[kind], u, v, weight: latency } : { op: "remove_edge", u, v }], timestamp: time };
  });
  const base = cg.call("create", {
    directed: false,
    digest: false,
    edits: [...net.ids.map((id) => ({ op: "add_node", id })), ...net.links(80).map(([a, b, weight]) => ({ op: "add_edge", u: net.ids[a], v: net.ids[b], weight }))],
  }).snapshot;
  for (const tables of [0, 1, 2, 4, 8]) {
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
  run(network, 0.4);
  figures["every table computed anew, µs per version"] = network.stats.perVersion;
  network.setMode("follow");
  assert.equal(network.check(), 0);

  // The whole window of five minutes, then moments anywhere in it.
  run(network, 320 - network.clock / 1e6);
  figures["versions kept in five minutes"] = network.kept;
  figures["memory of the engine then, MB"] = cg.memoryBytes / 1e6;
  const [opened, shown] = [[], []];
  for (let i = 0; i < 60; i++) {
    network.seek(network.main.oldest + ((i * 0.6180339887) % 1) * (network.main.time - network.main.oldest));
    start = now();
    network.table();
    shown.push(now() - start);
    opened.push(network.view.opened);
  }
  figures["open a version of the past, ms (median of 60)"] = median(opened);
  figures["the same, slowest of 60"] = Math.max(...opened);
  figures["open it and compute its routes, ms (median of 60)"] = median(shown);
  assert.equal(network.check(), 0);
  network.close();
  assert.deepEqual(cg.call("handles"), { snapshots: 0, indexes: 0 });
  runs.push(figures);
  console.error(`repetition ${repetition + 1} of ${repetitions}: ${Math.round(figures["the network flat out, versions per second"])} versions per second`);
}

await mkdir(outDir, { recursive: true });
await writeFile(join(outDir, "runs.json"), `${JSON.stringify({ node: process.version, seconds, runs }, null, 2)}\n`);
const show = (x) => (x >= 1000 ? Math.round(x).toLocaleString("en-US") : x >= 100 ? x.toFixed(0) : x.toFixed(2));
console.log(`| Figure | Median of ${repetitions} | Range |\n|---|---:|---:|`);
for (const name of Object.keys(runs[0])) {
  const values = runs.map((r) => r[name]);
  console.log(`| ${name} | ${show(median(values))} | ${show(Math.min(...values))}–${show(Math.max(...values))} |`);
}
