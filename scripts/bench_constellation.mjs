// Measures the network of the Constellation demo (site/demo/constellation) with the real WebAssembly
// module under Node.js: versions per second flat out, what a version costs when its route tables
// follow and when they are computed anew, how long it takes to open a version of the past, and the
// memory of the history that is kept.
//
//   node scripts/bench_constellation.mjs [--repetitions 5] [--seconds 60] [--wasm path] [--out build/bench-constellation]
//
// Every phase ends with a comparison of the very tables that were timed, outside the timed blocks
// and before they are released, with Dijkstra's algorithm on the links that the orbits give for that
// moment: the first table, the last ones of every phase, and the table, the links and the time of
// every version of the past that was opened. The tables in between are not compared here
// (tests/site/constellation.mjs does that). A difference ends the run.
//
// Writes the raw figures of every repetition as JSON to --out, once all of them are complete, and
// prints the medians as a Markdown table (docs/performance.md, "A version per event (0.5)"). On a
// processor with two kinds of cores, choose one: `cmd /c start /b /wait /high /affinity FFFF node
// scripts\bench_constellation.mjs` runs on the first 16 logical processors.

import { readFile } from "node:fs/promises";
import { load } from "../site/playground/chronograph.js";
import { APPEARS, CHANGES, Constellation, Cursor, DISAPPEARS, PRECISION, STEP } from "../site/demo/constellation/orbits.js";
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
const numbers = new Map(net.ids.map((id, i) => [id, i]));
const median = (values) => [...values].sort((x, y) => x - y)[values.length >> 1];
/** The number of a city's node. */
const node = (name) => numbers.get(name);
const city = (name) => node(name) - net.satellites;
const link = (a, b) => (a < b ? a * 0x10000 + b : b * 0x10000 + a);

/** Notes in `links`, latencies by link, what an event of the orbits changes. */
function apply(links, { kind, a, b, latency }) {
  if (kind === DISAPPEARS) links.delete(link(a, b));
  else links.set(link(a, b), latency);
}

/** The links at the start of step `step`. */
const linksOf = (step) => new Map(net.links(step).map(([a, b, latency]) => [link(a, b), latency]));

/** What a version of the network at `time` must hold, from the orbits alone: the links, and the time
 * of the last event until then. */
function momentAt(time) {
  const step = Math.floor(time / STEP);
  const links = linksOf(step);
  let last;
  for (const event of new Cursor(net, step).next()) {
    if (event.time > time) break;
    apply(links, event);
    last = event.time;
  }
  for (let before = step - 1; last === undefined && before >= 0; before--) last = new Cursor(net, before).next().at(-1)?.time;
  return { links, last: last ?? 0 };
}

/** The latency of every node from `source`, `undefined` without a way: Dijkstra's algorithm with a
 * bucket for each latency. */
function fastest(links, source) {
  const around = Array.from({ length: net.nodes }, () => []);
  for (const [both, latency] of links) {
    const [a, b] = [Math.floor(both / 0x10000), both % 0x10000];
    around[a].push([b, latency]);
    around[b].push([a, latency]);
  }
  const best = new Array(net.nodes).fill(undefined);
  best[source] = 0;
  const buckets = [[source]];
  for (let d = 0; d < buckets.length; d++) {
    for (const from of buckets[d] ?? []) {
      if (best[from] !== d * PRECISION) continue;
      for (const [to, latency] of around[from]) {
        const total = best[from] + latency;
        if (best[to] !== undefined && best[to] <= total) continue;
        best[to] = total;
        (buckets[total / PRECISION] ??= []).push(to);
      }
    }
  }
  return best;
}

/** Compares a version, and route tables that were computed or moved there, `[index, node it starts
 * from]`, with what the orbits say about its moment. */
function compare(cg, what, snapshot, tables, { links, last }) {
  const differs = (how) => {
    throw new Error(`${what}: ${how}`);
  };
  const { timestamp } = cg.call("info", { snapshot });
  if (timestamp !== last) differs(`the version of ${timestamp} µs instead of ${last} µs`);
  const { nodes, edges } = cg.content(snapshot);
  const right = edges.filter(({ u, v, weight }) => links.get(link(node(u), node(v))) === weight);
  if (nodes.length !== net.nodes || edges.length !== links.size || right.length !== links.size) differs("other links than at that moment");
  for (const [index, source] of tables) {
    const best = fastest(links, source);
    const { distances, tree } = cg.call("index_read", { index });
    const latency = new Map(distances.map(([id, distance]) => [node(id), distance]));
    const next = new Map(tree.map(([id, parent]) => [node(id), node(parent)]));
    for (let i = 0; i < net.nodes; i++) {
      if (latency.get(i) !== best[i]) differs(`${net.ids[i]} at ${latency.get(i)} µs from ${net.ids[source]} instead of ${best[i]} µs`);
      const step = next.get(i);
      const reached = best[i] !== undefined && i !== source;
      if (reached ? links.get(link(i, step)) !== best[i] - best[step] : step !== undefined) differs(`the route of ${net.ids[i]} from ${net.ids[source]}`);
    }
  }
}

/** One repetition on an engine of its own, the times read from `now` (ms): the figures by name, and
 * how many route tables were compared. */
export function measure(cg, work = WORK, now = () => performance.now()) {
  const figures = {};
  let compared = 0;
  const verify = (what, snapshot, tables, moment) => {
    compare(cg, what, snapshot, tables, moment);
    compared += tables.length;
  };
  const targets = ["London", "New York", "Singapore", "Mumbai", "Cairo", "Sydney", "São Paulo", "Johannesburg"];
  let start = now();
  const network = new Network(cg, net, { source: city("Tokyo"), targets: targets.map(city), now });
  figures["first version and its route table, ms"] = now() - start;
  /** Advances the network by `span` seconds of its time and returns what that took (ms). */
  const run = (span) => {
    network.playing = true;
    const begin = now();
    network.tick((1000 * span) / network.speed, Infinity);
    return now() - begin;
  };
  const verifyNetwork = (what) => verify(what, network.main.head, [[network.main.table, network.source]], momentAt(network.clock));
  verifyNetwork("the first version");

  // Flat out, once the engine is warm: with the orbits, and the engine's share alone.
  run(work.warmup);
  network.stats.perVersion = 0; // a moving average, which must not hold the warm-up
  let { versions } = network;
  const ms = run(work.seconds);
  figures["the network flat out, versions per second"] = (1000 * (network.versions - versions)) / ms;
  figures["the same, µs of the engine per version"] = network.stats.perVersion;
  verifyNetwork("the network flat out");

  // The engine alone, for one to eight route tables that follow the same events.
  const events = [];
  for (const cursor = new Cursor(net, 80); events.length < work.events; ) events.push(...cursor.next());
  const commits = events.map(({ time, kind, a, b, latency }) => {
    const [u, v] = [net.ids[a], net.ids[b]];
    return { edits: [OPS[kind] ? { op: OPS[kind], u, v, weight: latency } : { op: "remove_edge", u, v }], timestamp: time };
  });
  const end = { links: linksOf(80), last: events.at(-1).time };
  for (const event of events) apply(end.links, event);
  const base = cg.call("create", {
    directed: false,
    digest: false,
    edits: [...net.ids.map((id) => ({ op: "add_node", id })), ...net.links(80).map(([a, b, weight]) => ({ op: "add_edge", u: net.ids[a], v: net.ids[b], weight }))],
  }).snapshot;
  for (const tables of work.tables) {
    const sources = ["Tokyo", ...targets].slice(0, tables);
    let indexes = sources.map((source) => cg.call("index", { snapshot: base, kind: "shortest_paths", source, policy: "dynamic" }).index);
    let head = cg.call("commit", { parent: base, digest: false }).snapshot;
    start = now();
    for (let i = 0; i < commits.length; i += 1000) {
      const reply = cg.call("advance", { parent: head, commits: commits.slice(i, i + 1000), indexes, digest: false });
      cg.release([head], indexes);
      [head, indexes] = [reply.snapshot, reply.indexes.map((x) => x.index)];
    }
    figures[`advance with ${tables} route tables, µs per version`] = (1000 * (now() - start)) / commits.length;
    verify(`advance with ${tables} route tables`, head, indexes.map((index, i) => [index, node(sources[i])]), end);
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
  verify("one route table with three requests per version", head, [[index, node("Tokyo")]], end);
  cg.release([base, head], [index]);

  // Every table anew. The next mode begins with a table of its own.
  network.setMode("recompute");
  run(work.anew);
  figures["every table computed anew, µs per version"] = network.stats.perVersion;
  verifyNetwork("every table computed anew");
  network.setMode("follow");

  // The whole window of five minutes, then moments anywhere in it.
  run(work.past - network.clock / 1e6);
  figures["versions kept in five minutes"] = network.kept;
  figures["memory of the engine then, MB"] = cg.memoryBytes / 1e6;
  const [opened, shown, views] = [[], [], []];
  for (let i = 0; i < work.moments; i++) {
    network.seek(network.main.oldest + ((i * 0.6180339887) % 1) * (network.main.time - network.main.oldest));
    start = now();
    network.table();
    shown.push(now() - start);
    opened.push(network.view.opened);
    // The network would release the version when the clock moves on: it is compared below.
    views.push({ time: network.clock, ...network.view });
    network.view = null;
  }
  figures[`open a version of the past, ms (median of ${work.moments})`] = median(opened);
  figures[`the same, slowest of ${work.moments}`] = Math.max(...opened);
  figures[`open it and compute its routes, ms (median of ${work.moments})`] = median(shown);
  for (const view of views) {
    verify(`the version of the past at ${view.time} µs`, view.snapshot, [[view.index, network.source]], momentAt(view.time));
    cg.release([view.snapshot], [view.index]);
  }
  network.seek(Infinity);
  verifyNetwork("the network after five minutes");
  network.close();
  const { snapshots, indexes } = cg.call("handles");
  if (snapshots || indexes) throw new Error(`${snapshots} snapshots and ${indexes} indexes were not released`);
  return { figures, compared };
}

/** The script with the arguments `argv`; `once` is what a repetition does with a new engine. */
export async function main(argv, once = measure) {
  const { repetitions, seconds, wasm, out } = readOptions(argv, OPTIONS);
  const bytes = await readFile(wasm);
  const runs = [];
  let compared;
  for (let repetition = 1; repetition <= repetitions; repetition++) {
    const result = once(await load(bytes), { ...WORK, seconds });
    runs.push(measured(result.figures));
    ({ compared } = result);
    console.error(`repetition ${repetition} of ${repetitions}: ${Math.round(result.figures["the network flat out, versions per second"])} versions per second`);
  }
  const file = await writeReport(out, "runs.json", `${JSON.stringify({ node: process.version, seconds, compared, runs }, null, 2)}\n`);
  const show = (x) => (x >= 1000 ? Math.round(x).toLocaleString("en-US") : x >= 100 ? x.toFixed(0) : x.toFixed(2));
  console.log(`| Figure | Median of ${repetitions} | Range |\n|---|---:|---:|`);
  for (const name of Object.keys(runs[0])) {
    const values = runs.map((r) => r[name]);
    console.log(`| ${name} | ${show(median(values))} | ${show(Math.min(...values))}–${show(Math.max(...values))} |`);
  }
  console.log(`\n${compared} route tables compared in every repetition, Node.js ${process.version}; raw data: ${file}`);
}

await runScript(import.meta.url, main);
