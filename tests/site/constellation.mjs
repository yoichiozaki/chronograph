// Tests of the Constellation demo below its page: the orbit model against plain geometry, and the
// network on the engine against that geometry and an independent Dijkstra, in every mode, in the
// past, on branches and over a long run.
//   node tests/site/constellation.mjs [path/to/chronograph_wasm.wasm]

import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { readFile } from "node:fs/promises";
import { pathToFileURL } from "node:url";
import { Worker } from "node:worker_threads";
import { load } from "../../site/playground/chronograph.js";
import {
  APPEARS,
  CHANGES,
  Constellation,
  Cursor,
  DISAPPEARS,
  EARTH_RADIUS,
  PRECISION,
  SHELLS,
  STEP,
  inFibre,
  overGround,
} from "../../site/demo/constellation/orbits.js";
import { Curve, FAILS } from "../../site/demo/constellation/history.js";
import { Network, REFRESH, STRETCH } from "../../site/demo/constellation/network.js";
import { clockText } from "../../site/demo/constellation/strip.js";

const wasm = process.argv[2] ?? "target/wasm32-unknown-unknown/wasm/chronograph_wasm.wasm";
const cg = await load(await readFile(wasm));
const earth = JSON.parse(await readFile("site/demo/constellation/earth.json", "utf8"));
const parity = JSON.parse(await readFile("tests/site/constellation_parity.json", "utf8"));
const net = new Constellation(earth.cities);
const city = (name) => {
  const i = earth.cities.findIndex(([n]) => n === name);
  assert.notEqual(i, -1, name);
  return i;
};
let checks = 0;
const check = async (label, fn) => {
  await fn();
  checks += 1;
  console.log(`ok - constellation: ${label}`);
};

const SECOND = 1_000_000;
const key = (a, b) => (a < b ? `${a} ${b}` : `${b} ${a}`);
const sorted = (map) => [...map].sort(([x], [y]) => (x < y ? -1 : 1));

/** The links at `time` as a map, by replaying the events since step `from`; `lost` holds the time
 * at which each lost satellite fails. */
function linksAt(time, lost = new Map(), from = 0, on = net) {
  const links = new Map(on.links(from).map(([a, b, latency]) => [key(a, b), latency]));
  const cursor = new Cursor(on, from);
  while (cursor.time < time) {
    for (const { time: at, kind, a, b, latency } of cursor.next()) {
      if (at > time) break;
      if (kind === DISAPPEARS) links.delete(key(a, b));
      else links.set(key(a, b), latency);
    }
  }
  for (const link of [...links.keys()]) {
    if (link.split(" ").some((node) => (lost.get(Number(node)) ?? Infinity) <= time)) links.delete(link);
  }
  return links;
}

/** The links of a snapshot, read from the engine. */
function linksOf(snapshot) {
  const { nodes, edges } = cg.content(snapshot);
  const number = new Map(net.ids.map((id, i) => [id, i]));
  return {
    nodes: new Set(nodes.map(({ id }) => number.get(id))),
    links: new Map(edges.map(({ u, v, weight }) => [key(number.get(u), number.get(v)), weight])),
  };
}

/** Dijkstra with a plain array of buckets, latency by node; no code shared with the engine. */
function dijkstra(links, source) {
  const around = Array.from({ length: net.nodes }, () => []);
  for (const [link, latency] of links) {
    const [a, b] = link.split(" ").map(Number);
    around[a].push([b, latency]);
    around[b].push([a, latency]);
  }
  const best = new Array(net.nodes).fill(null);
  const buckets = [[source]];
  best[source] = 0;
  for (let d = 0; d < buckets.length; d++) {
    for (const node of buckets[d] ?? []) {
      if (best[node] !== d * PRECISION) continue;
      for (const [next, latency] of around[node]) {
        const total = best[node] + latency;
        if (best[next] !== null && best[next] <= total) continue;
        best[next] = total;
        (buckets[total / PRECISION] ??= []).push(next);
      }
    }
  }
  return best;
}

function tableOf(network, index) {
  const { latency } = network.read(index);
  return Array.from(latency, (x) => (Number.isNaN(x) ? null : x));
}

/** The page's worker in a thread, as a browser runs it. `send` gives it a command and returns its number, under
 * which `answers` has what the worker says to it; `frame` waits for one that knows of all commands so far
 * and that `good` accepts. The page draws every frame `slow` ms after it came. */
function startWorker({ slow = 0, ...options } = {}) {
  const module = new URL("../../site/demo/constellation/worker.js", import.meta.url).href;
  const thread = new Worker(
    `const { parentPort } = require("node:worker_threads");
    const { readFile } = require("node:fs/promises");
    globalThis.postMessage = (message, transfer) => parentPort.postMessage(message, transfer);
    globalThis.fetch = async (url) => new Response(await readFile(new URL(url)), { headers: { "content-type": "application/wasm" } });
    globalThis.onmessage = null;
    // A browser takes turns between messages from the page and those that the worker sends to itself;
    // Node would hand on a thousand of the latter first.
    globalThis.MessageChannel = class {
      port1 = {};
      port2 = { postMessage: (data) => setImmediate(() => this.port1.onmessage({ data })) };
    };
    import(${JSON.stringify(module)}).then(() => parentPort.on("message", (data) => globalThis.onmessage({ data })));`,
    { eval: true },
  );
  let [asked, last, waiting] = [0, null, []];
  const [errors, answers] = [[], new Map()];
  thread.on("message", (message) => {
    if (message.type === "ready") return;
    if (message.type === "error") errors.push(message.message);
    else last = message;
    for (const { n, ...answer } of message.answers ?? []) answers.set(n, answer);
    waiting = waiting.filter((look) => !look());
    if (message.type === "frame") setTimeout(() => thread.postMessage({ type: "drawn" }), slow);
  });
  const send = (type, fields = {}) => {
    thread.postMessage({ type, n: ++asked, ...fields });
    return asked;
  };
  const frame = (good = () => true, n = asked) =>
    new Promise((ok, fail) => {
      const look = () => {
        if (errors.length) fail(new Error(errors[0]));
        else if (last !== null && last.done >= n && good(last)) ok(last);
        else return false;
        return true;
      };
      if (!look()) waiting.push(look);
    });
  send("start", { cities: earth.cities, targets: everywhere, seconds: 20, engine: pathToFileURL(wasm).href, source: city("Tokyo"), mode: "follow", speed: 30, visible: true, ...options });
  return { send, frame, answers, stop: () => thread.terminate() };
}

/** Lets the clock run `seconds` of network time at a time budget that never ends. */
function run(network, seconds) {
  network.playing = true;
  network.tick((1000 * seconds) / network.speed, Infinity);
  network.playing = false;
}

/** How long after the version on display `time` is: a branch begins with that version. */
const until = (network, time) => time - network.line.timeOf(network.version);

const everywhere = ["London", "New York", "São Paulo", "Sydney", "Johannesburg", "Mumbai", "Los Angeles", "Singapore"].map(city);
const start = (options = {}) => new Network(cg, net, { source: city("Tokyo"), targets: everywhere, window: 60 * SECOND, ...options });

await check("ground distances agree with Python to a metre, even at the antipode", () => {
  for (const [source, target, km] of parity.ground_km) {
    const a = earth.cities[city(source)];
    const b = target === "antipode" ? [target, -a[1], a[2] - 180] : earth.cities[city(target)];
    assert.ok(Math.abs(overGround(a, b) - km) < 0.001, `${source} to ${target}`);
  }
});

await check("the shells are the authorized ones, and orbits obey Kepler", () => {
  assert.equal(net.satellites, 4408);
  assert.deepEqual(SHELLS.map((s) => s.planes * s.slots), [1584, 1584, 720, 348, 172]);
  assert.equal(new Set(net.ids).size, net.nodes);
  // A satellite is over the same point of its orbit after a period, 95.6 minutes at 550 km.
  const period = (2 * Math.PI) / net.rate[0];
  assert.ok(Math.abs(period / 60 - 95.6) < 0.1, `${period / 60} min`);
  const inertial = (seconds) => {
    const p = net.positions(seconds);
    const turned = 7.2921159e-5 * seconds;
    const [x, y, z] = [p[3 * 100], p[3 * 100 + 1], p[3 * 100 + 2]];
    return [x * Math.cos(turned) - y * Math.sin(turned), x * Math.sin(turned) + y * Math.cos(turned), z];
  };
  const [before, after] = [inertial(500), inertial(500 + period)];
  assert.ok(Math.hypot(...before.map((x, i) => x - after[i])) < 1e-6);
  assert.ok(Math.abs(Math.hypot(...before) - EARTH_RADIUS - 550) < 1e-9);
  const speed = Math.hypot(...inertial(500.5).map((x, i) => x - inertial(499.5)[i]));
  assert.ok(Math.abs(speed * 3600 - 27_300) < 100, `${speed * 3600} km/h`);
  // Tokyo to London: 9,560 km over the ground, 47 ms in glass.
  assert.ok(Math.abs(overGround(earth.cities[city("Tokyo")], earth.cities[city("London")]) - 9560) < 20);
  assert.ok(Math.abs(inFibre(9560) / 1000 - 46.9) < 0.1);
});

await check("every link lasts and measures what the geometry says", () => {
  // Checked against positions computed here, 25 degrees of elevation from its definition.
  const positions = net.positions(77);
  const at = (i) => positions.subarray(3 * i, 3 * i + 3);
  for (const c of [0, 21, 60, 115]) {
    const [, latitude, longitude] = earth.cities[c];
    const [lat, lon] = [(latitude * Math.PI) / 180, (longitude * Math.PI) / 180];
    const up = [Math.cos(lat) * Math.cos(lon), Math.cos(lat) * Math.sin(lon), Math.sin(lat)];
    const seen = [];
    for (let i = 0; i < net.satellites; i++) {
      const to = [...at(i)].map((x, k) => x - 6371 * up[k]);
      const elevation = Math.asin(to.reduce((sum, x, k) => sum + x * up[k], 0) / Math.hypot(...to));
      if ((elevation * 180) / Math.PI >= 25) seen.push(i);
    }
    assert.deepEqual(net.near(c, positions), seen);
    assert.ok(seen.length >= 5);
  }
  // Satellites of one plane keep their distance; neighbors in the next plane do not.
  const apart = (p, [a, b]) => Math.hypot(...[0, 1, 2].map((k) => p[3 * a + k] - p[3 * b + k]));
  const later = net.positions(900);
  for (const pair of [net.alongPlane[5], net.alongPlane[4000]]) assert.ok(Math.abs(apart(positions, pair) - apart(later, pair)) < 1e-6);
  assert.ok(Math.abs(apart(positions, net.acrossPlanes[5]) - apart(later, net.acrossPlanes[5])) > 10);
  // Four neighbors for each satellite, across the seams as well; two in the polar shells.
  const degree = new Array(net.satellites).fill(0);
  for (const pair of [...net.alongPlane, ...net.acrossPlanes]) for (const i of pair) degree[i]++;
  degree.forEach((d, i) => assert.equal(d, net.shellOf[i] < 3 ? 4 : 2));
  // Every laser stays above the atmosphere, 80 km, at any time.
  const longest = (r) => 2 * Math.sqrt(r * r - (6371 + 80) ** 2);
  for (const p of [positions, later, net.positions(2000)]) {
    for (const pair of [...net.alongPlane, ...net.acrossPlanes]) assert.ok(apart(p, pair) < longest(net.radius[net.shellOf[pair[0]]]));
  }
});

await check("the events lead from the links of one step to those of the next, from wherever they start", () => {
  const cursor = new Cursor(net);
  const links = new Map(net.links(0).map(([a, b, latency]) => [key(a, b), latency]));
  let [last, count, longest] = [0, 0, 0];
  const since = new Map();
  for (let step = 0; step < 1200; step++) {
    const events = cursor.next();
    for (const { time, kind, a, b, latency } of events) {
      assert.ok(time >= last && time > step * STEP && time <= (step + 1) * STEP);
      last = time;
      const link = key(a, b);
      assert.equal(links.has(link), kind !== APPEARS);
      if (kind === DISAPPEARS) {
        links.delete(link);
        if (since.has(link)) longest = Math.max(longest, time - since.get(link));
      } else {
        if (kind === CHANGES) assert.equal(Math.abs(links.get(link) - latency) % PRECISION, 0);
        else since.set(link, time);
        assert.notEqual(links.get(link), latency);
        links.set(link, latency);
      }
    }
    count += events.length;
    if (step % 171 === 0) assert.deepEqual(sorted(links), sorted(new Map(net.links(step + 1).map(([a, b, l]) => [key(a, b), l]))));
    if (step === 400) assert.deepEqual(new Cursor(net, 400).next(), events);
  }
  assert.ok(count / 300 > 1500, `${count / 300} events per second of network time`);
  assert.ok(longest > 200 * SECOND && longest < 300 * SECOND, `a link to the ground lasted ${longest / SECOND} s`);
});

await check("the events are those of examples/constellation.py", () => {
  const cursor = new Cursor(net);
  const hash = createHash("sha256");
  let events = 0;
  for (let step = 0; step < parity.steps; step++) {
    for (const { time, kind, a, b, latency } of cursor.next()) {
      hash.update(`${time} ${kind} ${net.ids[a]} ${net.ids[b]} ${latency}\n`);
      events++;
    }
  }
  assert.deepEqual({ events, sha256: hash.digest("hex") }, parity.events);
});

await check("every version holds the links of its moment, and the routes are the fastest", () => {
  const network = start();
  assert.equal(cg.call("info", { snapshot: network.main.head }).digest, parity.digests[0]);
  run(network, parity.steps / 4);
  assert.equal(cg.call("info", { snapshot: network.main.head }).digest, parity.digests[1], "the same graph as in Python");
  run(network, 25 - parity.steps / 4);
  const { head, table, versions } = network.main;
  const { nodes, links } = linksOf(head);
  assert.equal(nodes.size, net.nodes);
  assert.deepEqual(sorted(links), sorted(new Map(net.links(100).map(([a, b, l]) => [key(a, b), l]))));
  assert.deepEqual(tableOf(network, table), dijkstra(links, network.source));
  // One version per event, and none of them needed a rebuild.
  let events = 0;
  for (const cursor = new Cursor(net); cursor.step < 100; ) events += cursor.next().length;
  assert.equal(versions, events);
  assert.equal(network.check(), 0);
  // The path adds up to the latency, in the table that follows and in the one that is shown at rest.
  for (const playing of [true, false]) {
    network.playing = playing;
    for (const { latency, path } of network.routes()) {
      assert.equal(path[0], network.source);
      assert.equal(path.slice(1).reduce((sum, node, i) => sum + links.get(key(path[i], node)), 0), latency);
    }
  }
  network.close();
});

await check("the latency curve is exact at every single version", () => {
  const network = start();
  run(network, 1.5);
  const target = 4;
  const curve = network.main.curves[target];
  const cursor = new Cursor(net);
  let [compared, jumps] = [0, 0];
  const links = new Map(net.links(0).map(([a, b, latency]) => [key(a, b), latency]));
  for (let step = 0; step < 6; step++) {
    for (const { time, kind, a, b, latency } of cursor.next()) {
      if (kind === DISAPPEARS) links.delete(key(a, b));
      else links.set(key(a, b), latency);
      // Dijkstra for each version takes a while: compare every eighth, and all that matter.
      const now = curve.at(time);
      const jump = curve.times.includes(time);
      if (jump) jumps++;
      if (jump || compared++ % 40 === 0) assert.equal(now, dijkstra(links, network.source)[net.satellites + everywhere[target]], `${time}`);
    }
  }
  assert.ok(jumps >= 1 && compared > 2000, `${jumps} changes in ${compared} versions`);
  network.close();
});

await check("any kept moment opens as it was, across cut histories", () => {
  const network = start({ window: 25 * SECOND });
  run(network, 42);
  const { main } = network;
  assert.ok(main.stretches.length >= 2 && main.log.from === STRETCH * Math.floor((42 * SECOND) / STRETCH));
  // The oldest version is the first one that was made within the last 25 seconds.
  const next = new Cursor(net, (17 * SECOND) / STEP).next()[0].time;
  assert.ok(next > 17 * SECOND && main.oldest === next && main.timeOf(main.first - 1) <= 17 * SECOND);
  assert.ok(main.stretches[0].log.from <= main.start && main.start <= main.oldest);
  assert.ok([...main.stretches, main].every(({ log }, i) => !i || log.from === main.stretches[i - 1].to));
  for (const time of [next, 19_999_999, 20_000_000, 20_000_001, 31_234_567, 40_000_000, 41_700_123]) {
    network.seek(time);
    assert.equal(network.clock, time);
    assert.equal(network.live, false);
    const index = network.table();
    const { links } = linksOf(network.view.snapshot);
    assert.deepEqual(sorted(links), sorted(linksAt(time, new Map(), 60)), `${time}`);
    assert.deepEqual(tableOf(network, index), dijkstra(links, network.source));
  }
  // Beyond both ends the clock stops at the end, and turning it back costs nothing for good.
  network.seek(0);
  assert.equal(network.clock, main.oldest);
  network.seek(Infinity);
  assert.ok(network.live && network.clock === 42 * SECOND);
  assert.deepEqual(cg.call("handles"), { snapshots: 1 + main.stretches.length, indexes: 1 });
  // From the past, the clock runs through known versions before new ones follow.
  network.seek(35 * SECOND);
  const { versions } = main;
  run(network, 5);
  assert.deepEqual([network.clock, main.versions, network.live], [40 * SECOND, versions, false]);
  run(network, 5);
  assert.ok(network.clock === 45 * SECOND && network.live && main.versions > versions);
  network.close();
  assert.deepEqual(cg.call("handles"), { snapshots: 0, indexes: 0 });
});

await check("every version that is counted opens by its number, also when several share a microsecond", () => {
  // The changes in their order, from the orbits alone: version n holds the first n of them.
  const events = [];
  for (const cursor = new Cursor(net); cursor.time < 42 * SECOND; ) events.push(...cursor.next());
  const network = start({ window: 25 * SECOND });
  run(network, 1);
  const { main } = network;
  const early = events.filter((e) => e.time <= SECOND).length;
  assert.deepEqual([main.first, main.last, network.kept, network.live], [0, early, early + 1, true]);
  assert.ok(new Set(events.slice(0, early).map((e) => e.time)).size < early - 40, "moments alone do not tell them apart");
  for (let n = 0; n <= early; n++) {
    const snapshot = main.open(n);
    const same = cg.call("as_of", { snapshot, time: SECOND, digest: false });
    cg.release([snapshot, same.snapshot]);
    assert.deepEqual([same.depth, same.timestamp], [n, n ? events[n - 1].time : 0]);
  }
  // Every version of the present holds what its number says, on both sides of the cuts of its history.
  run(network, 41);
  const first = events.filter((e) => e.time <= 17 * SECOND).length + 1;
  assert.deepEqual([main.first, main.last, network.kept], [first, events.length, events.length - first + 1]);
  const cuts = main.stretches.map((s) => s.log.last).filter((n) => n > first);
  assert.ok(cuts.length >= 3);
  const shared = [18238, 18239, 18240, 52370, 52371, 52372, 70302, 70303, 70304, 70305].filter((n) => n > first);
  for (const [i, j] of [[52370, 52372], [70302, 70305]]) assert.equal(events[i - 1].time, events[j - 1].time);
  const samples = new Set([first, first + 1, ...shared, ...cuts.flatMap((n) => [n - 1, n, n + 1]), events.length - 1, events.length]);
  const links = new Map(net.links(0).map(([a, b, latency]) => [key(a, b), latency]));
  events.forEach(({ time, kind, a, b, latency }, i) => {
    const before = links.get(key(a, b));
    if (kind === DISAPPEARS) links.delete(key(a, b));
    else links.set(key(a, b), latency);
    const n = i + 1;
    if (!samples.has(n)) return;
    network.open(n);
    assert.deepEqual([network.version, network.live, network.clock], [n, n === events.length, time]);
    const index = network.table();
    assert.deepEqual(sorted(linksOf(network.live ? main.head : network.view.snapshot).links), sorted(links), `version ${n}`);
    if (n % 5 === 0) assert.deepEqual(tableOf(network, index), dijkstra(links, network.source));
    // What made it, as the engine tells it.
    const together = events.flatMap((e, k) => (e.time === time ? [k + 1] : []));
    const values = { [APPEARS]: { after: latency }, [CHANGES]: { before, after: latency }, [DISAPPEARS]: { before } }[kind];
    assert.deepEqual(network.change(), { time, place: together.indexOf(n) + 1, of: together.length, kind, a, b, ...values });
    const from = Math.max(first, n - 4);
    const around = events.slice(from - 1, n + 4);
    assert.deepEqual(network.around(4), { first: from, times: around.map((e) => e.time), kinds: around.map((e) => e.kind) });
  });
  // The clock alone stands for the last version of its microsecond, and beyond both ends is the end.
  network.seek(events[70302].time);
  assert.equal(network.version, 70305);
  // A number that names no version opens nothing. Steps end at the ends.
  for (const n of [-5, first - 1, first + 0.5, events.length + 1, NaN, Infinity]) {
    assert.equal(network.open(n), false);
    assert.deepEqual([network.version, network.clock], [70305, events[70302].time], `version ${n}`);
  }
  assert.ok(network.open(first + 1) && network.version === first + 1);
  network.step(-1);
  assert.deepEqual([network.version, network.clock], [first, main.oldest]);
  network.step(-1);
  assert.equal(network.version, first);
  network.step(2);
  assert.equal(network.version, first + 2);
  network.step(events.length);
  assert.ok(network.version === events.length && network.live);
  // From a chosen version the clock runs on.
  network.open(70303);
  run(network, 0.5);
  assert.equal(network.version, events.filter((e) => e.time <= network.clock).length);
  network.close();
  assert.deepEqual(cg.call("handles"), { snapshots: 0, indexes: 0 });
});

await check("the two changes of the microsecond 7,448 are versions 10 and 11, with a depth and a change each", () => {
  const network = start();
  run(network, 0.01);
  const seen = [10, 11].map((n) => {
    network.open(n);
    network.table();
    const { depth, timestamp } = cg.call("info", { snapshot: network.view.snapshot });
    return [network.clock, timestamp, depth, network.change()];
  });
  const change = { time: 7448, of: 2, kind: CHANGES };
  const launch = new Map(net.links(0).map(([a, b, latency]) => [key(a, b), latency]));
  assert.deepEqual(seen, [
    [7448, 7448, 10, { ...change, place: 1, a: 4467, b: 3894, before: launch.get(key(4467, 3894)), after: 2340 }],
    [7448, 7448, 11, { ...change, place: 2, a: 4478, b: 2091, before: launch.get(key(4478, 2091)), after: 2620 }],
  ]);
  network.open(0);
  assert.deepEqual([network.clock, network.change()], [0, { time: 0, place: 0, of: 0, kind: null }]);
  assert.deepEqual(network.around(2), { first: 0, times: [0, ...[1, 2].map((n) => network.main.timeOf(n))], kinds: [0, CHANGES, CHANGES] });
  network.close();
});

await check("a branch goes on from any single version, with the changes that follow it in its microsecond", () => {
  const network = start({ window: 40 * SECOND });
  run(network, 11);
  // From the second of three changes in one microsecond the branch makes the third one, and no other again.
  network.open(18_239);
  assert.deepEqual([network.change().place, network.change().of], [2, 3]);
  network.lose([{ after: 0, satellite: 4000 }]);
  const moment = network.clock;
  run(network, 0.002);
  const later = [];
  for (const cursor = new Cursor(net, Math.floor(moment / STEP)); cursor.time < network.clock; ) later.push(...cursor.next());
  const [, , third, ...others] = later.filter((e) => e.time >= moment && e.time <= network.clock);
  assert.deepEqual(network.branch.log.change(18_240), third);
  assert.equal(network.branch.versions, 1 + 1 + others.filter((e) => e.a !== 4000 && e.b !== 4000).length);
  network.discard();
  // A plane is lost in the microsecond in which a stretch of the history ends: 22 versions.
  const plane = net.planeOf.flatMap((p, i) => (p === 3 ? [i] : []));
  network.seek(STRETCH - 1);
  const { version } = network;
  network.lose(plane.map((satellite) => ({ after: until(network, STRETCH), satellite })));
  run(network, 1);
  assert.equal(network.branch.stretches.at(-1).log.last, version + plane.length);
  for (const lost of [0, 1, 5, 21, 22]) {
    network.open(version + lost);
    network.table();
    assert.equal(linksOf(network.view.snapshot).nodes.size, net.nodes - lost);
    assert.equal(network.line.failed(network.version), lost);
    if (lost) assert.deepEqual({ ...network.change(), links: 0 }, { time: STRETCH, place: lost, of: 22, kind: FAILS, a: plane[lost - 1], b: plane[lost - 1], links: 0 });
  }
  // From the fifth of them on, the other 17 satellites keep flying.
  network.open(version + 5);
  network.lose([{ after: 0, satellite: plane[0] }, { after: 0, satellite: 4000 }]);
  assert.deepEqual([network.version, network.clock, network.live, network.branch.versions], [version + 5, STRETCH, true, 0]);
  run(network, 1.5);
  const lost = new Map([...plane.slice(0, 5).map((satellite) => [satellite, STRETCH]), [4000, STRETCH + 1]]);
  assert.deepEqual(sorted(linksOf(network.branch.head).links), sorted(linksAt(STRETCH + 1.5 * SECOND, lost)));
  assert.equal(network.check(), 0);
  // Its past is the common one, by number and by time.
  network.open(version - 3);
  const [{ time }, snapshot] = [network.change(), network.main.open(version - 3)];
  network.table();
  assert.equal(cg.call("info", { snapshot: network.view.snapshot }).digest, cg.call("info", { snapshot }).digest);
  assert.equal(time, network.main.timeOf(version - 3));
  cg.release([snapshot]);
  network.close();

  // Version 157,821 changes a link at 92.25 s sharp, where one step of the orbits ends and the next
  // begins. Lose a satellite in the same microsecond, and branch between the two changes.
  const sharp = start({ window: 20 * SECOND });
  sharp.speed = 1000;
  run(sharp, 93);
  sharp.seek(92_250_000 - 1);
  assert.equal(sharp.version, 157_820);
  sharp.lose([{ after: until(sharp, 92_250_000), satellite: 100 }]);
  run(sharp, 0.01);
  sharp.open(157_821);
  assert.deepEqual([sharp.change().kind, sharp.change().of], [FAILS, 2]);
  sharp.lose([{ after: 5, satellite: 200 }]);
  run(sharp, 0.001);
  sharp.open(157_822);
  const before = linksAt(92_250_000 - 1, new Map(), 360).get(key(4480, 988));
  assert.deepEqual(sharp.change(), { time: 92_250_000, place: 2, of: 2, kind: CHANGES, a: 4480, b: 988, before, after: 2560 });
  assert.deepEqual(sorted(linksOf(sharp.branch.head).links), sorted(linksAt(92_251_000, new Map([[100, 92_250_000], [200, 92_250_005]]), 360)));
  sharp.close();
  assert.deepEqual(cg.call("handles"), { snapshots: 0, indexes: 0 });
});

await check("a version that was chosen stays until another one is, whatever happens to the lines", () => {
  const network = start({ window: 40 * SECOND });
  run(network, 11);
  const { main } = network;
  /** What the page shows, and where the next step leads. */
  const shown = () => {
    const out = [network.shown, network.version, network.clock, network.live, network.change(), network.routes()];
    network.step(1);
    out.push(network.version);
    network.step(-1);
    return JSON.stringify(out);
  };
  // The versions 18,238 to 18,240 share a microsecond, so the clock alone stands for the last one.
  network.open(18_239);
  const chosen = shown();
  assert.equal(JSON.parse(chosen)[1], 18_239);
  network.lose([{ after: 0, satellite: 4000 }]);
  assert.deepEqual([network.shown, network.version, network.branch.common], [1, 18_239, 18_239]);
  run(network, 0.5);
  // Back to that version of the network as it is, which is selected already.
  network.show(0);
  network.open(18_239);
  assert.equal(shown(), chosen);
  network.show(0);
  assert.equal(shown(), chosen, "after a click on the line on display");
  // Both lines have it, so it stays when they change. The loss is the branch's alone: there the clock decides.
  network.show(1);
  assert.deepEqual([network.shown, network.version, network.clock], [1, 18_239, main.timeOf(18_239)]);
  network.show(0);
  assert.equal(shown(), chosen, "after a look at the branch");
  network.show(1);
  network.open(18_241);
  assert.equal(network.change().kind, FAILS);
  network.show(0);
  assert.deepEqual([network.version, network.clock], [18_240, main.timeOf(18_239) + 1]);
  // A line that does not exist changes nothing. Without the branch the version is the same, whichever line was on
  // display; and a moment that the network has not reached yet is its newest one.
  network.show(2);
  network.open(18_239);
  network.discard();
  assert.equal(shown(), chosen, "without the branch");
  network.lose([{ after: 0, satellite: 4000 }]);
  run(network, 0.5);
  network.open(18_239);
  network.discard();
  assert.equal(shown(), chosen, "without the branch that was on display");
  network.discard();
  assert.equal(shown(), chosen, "without a branch to drop");
  // While nobody has chosen a version, the clock goes on being what counts, on both lines.
  network.seek(main.timeOf(18_239));
  network.lose([{ after: 0, satellite: 4000 }]);
  run(network, 0.5);
  const { clock } = network;
  network.show(0);
  assert.deepEqual([network.clock, network.version], [clock, main.versionAt(clock)]);
  // Whoever asks for the number that the clock has led to has chosen it, too: the branch, in which a satellite is
  // lost a microsecond after that version was made, keeps it.
  network.show(0);
  network.open(18_240);
  network.lose([{ after: 0, satellite: 4000 }]);
  run(network, 0.5);
  network.show(0);
  const later = main.timeOf(18_240) + 1;
  assert.ok(main.timeOf(18_241) > later);
  for (const [ask, version] of [[false, 18_241], [true, 18_240]]) {
    network.show(0);
    network.seek(later);
    if (ask) assert.ok(network.open(18_240));
    assert.deepEqual([network.version, network.clock], [18_240, later]);
    network.show(1);
    assert.equal(network.version, version, ask ? "asked for" : "by the clock");
  }
  // A new branch from a branch replaces it, although the same line stays on display.
  network.show(1);
  network.open(18_100);
  network.lose([{ after: 0, satellite: 4001 }]);
  assert.deepEqual([network.shown, network.version, network.live, network.branch.common], [1, 18_100, true, 18_100]);
  network.close();
  assert.deepEqual(cg.call("handles"), { snapshots: 0, indexes: 0 });
});

await check("the count and the numbers are those of the line on display", () => {
  const network = start({ window: 2 * SECOND });
  const counts = () => {
    const { first, last } = network.line;
    assert.deepEqual([first - 1, first, last, last + 1].map((n) => network.open(n)), [false, true, true, false]);
    assert.equal(network.kept, last - first + 1);
    return network.kept;
  };
  // The launch is a version that can be opened, from the start and as long as it is kept.
  assert.deepEqual([counts(), network.versions], [1, 1]);
  run(network, 1);
  const all = counts();
  assert.equal(all, network.versions);
  // A branch from the past has a hundred versions of the network as it is, and its own.
  network.open(100);
  network.lose([{ after: 0, satellite: 0 }]);
  run(network, 0.01);
  assert.equal(counts(), 101 + network.branch.versions);
  assert.ok(network.kept < all / 10);
  network.show(0);
  assert.equal(counts(), all);
  // The same later, when the launch cannot be opened any more, on both sides.
  network.show(1);
  network.seek(Infinity);
  run(network, 4);
  const later = counts();
  network.show(0);
  assert.ok(network.main.first > all && network.branch.first > 0 && counts() !== later);
  network.close();
});

await check("the target stays when the source changes, and the source is never the target", () => {
  const network = start();
  const [london, cairo, sydney, moscow] = ["London", "Cairo", "Sydney", "Moscow"].map(city);
  assert.deepEqual([network.target, network.targets], [everywhere[0], everywhere]);
  network.setTarget(sydney);
  network.setSource(london);
  assert.deepEqual([network.target, network.targets], [sydney, everywhere.filter((c) => c !== london)]);
  // The source itself: nothing changes, and no city leaves the list for it.
  network.setTarget(london);
  assert.deepEqual([network.target, network.targetCities], [sydney, everywhere]);
  // The target becomes the source: the next one in the list takes its place, the last one at the end.
  const next = everywhere[everywhere.indexOf(sydney) + 1];
  network.setSource(sydney);
  assert.equal(network.target, next);
  network.setTarget(everywhere.at(-1));
  network.setSource(everywhere.at(-1));
  assert.equal(network.target, everywhere.at(-2));
  network.setTarget(moscow);
  assert.deepEqual([network.target, network.targets], [moscow, [...everywhere.slice(0, -1), moscow]]);
  network.setSource(cairo);
  assert.deepEqual([network.target, network.routes().map((r) => r.city)], [moscow, [...everywhere.slice(0, -1), moscow]]);
  network.close();
});

await check("commands that cross the frames mean what they say in the state that they find", async () => {
  const [tokyo, london, cairo] = ["Tokyo", "London", "Cairo"].map(city);
  // What is chosen while the engine loads holds from the first frame on.
  const page = startWorker({ slow: 30 });
  page.send("source", { source: london });
  page.send("speed", { speed: 10 });
  let frame = await page.frame();
  assert.deepEqual([frame.source, frame.speed, frame.target], [london, 10, everywhere[1]]);
  // The row of the city that has just become the source, still on display.
  page.send("source", { source: tokyo });
  page.send("target", { city: london });
  assert.equal((await page.frame()).target, london);
  for (const mode of ["follow", "recompute", "refresh"]) {
    page.send("mode", { mode });
    page.send("source", { source: london });
    page.send("target", { city: london });
    frame = await page.frame();
    assert.deepEqual([frame.source, frame.mode, frame.routes.length], [london, mode, everywhere.length - 1]);
    assert.ok(frame.target !== london && frame.routes.some((r) => r.city === frame.target));
    // It plays and rewinds as before.
    page.send("play", { playing: true });
    const later = frame.time + 200_000;
    await page.frame(({ time }) => time >= later);
    page.send("play", { playing: false });
    page.send("seek", { by: -100_000 });
    const { time } = await page.frame();
    page.send("target", { city: cairo });
    page.send("source", { source: tokyo });
    page.send("target", { city: london });
    frame = await page.frame();
    assert.deepEqual([frame.source, frame.target, frame.time, frame.live], [tokyo, london, time, false]);
    page.send("seek", { time: Infinity });
  }
  // Steps count from where the network is, not from what the page has seen of it.
  frame = await page.frame();
  for (let i = 0; i < 5; i++) page.send("step", { by: -1 });
  for (let i = 0; i < 3; i++) page.send("seek", { by: -1000 });
  const moved = await page.frame();
  const { first, times } = frame.around;
  assert.equal(moved.time, times[frame.version - 5 - first] - 3000);
  assert.equal(moved.version, first + times.filter((time) => time <= moved.time).length - 1);
  // A number that the line does not have is answered, and the display stays.
  page.send("step", { by: -1 });
  page.send("open", { version: moved.last + 1 });
  frame = await page.frame();
  assert.deepEqual([frame.version, frame.answers], [moved.version - 1, [{ n: frame.done, missing: moved.last + 1 }]]);
  // The first hop is that of the route from the new source.
  page.send("source", { source: cairo });
  page.send("cut");
  frame = await page.frame();
  const [{ gone, target }, ...others] = frame.answers;
  assert.ok(net.near(cairo, net.positions(frame.time / SECOND)).includes(gone), "a satellite above Cairo");
  assert.deepEqual([target, others, frame.shown, frame.lines.length, frame.playing], [frame.target, [], 1, 2, true]);
  await page.stop();
});

await check("a way that is only drawn is no route: there is nothing to cut, and what is to fail still fails", async () => {
  const route = ({ routes, target }) => routes.find((r) => r.city === target);
  const state = ({ version, last, time, playing, shown, lines, routes }) => ({ version, last, time, playing, shown, lines, routes });
  // The way that the old table has to London breaks at its first hop, or further on; another satellite fails later.
  for (const hop of [1, 3]) {
    const page = startWorker({ mode: "refresh", speed: 1, slow: 3 });
    const { target, routes } = await page.frame();
    const { path } = route({ routes, target });
    page.send("lose", { losses: [{ after: 0, satellite: path[hop] }, { after: 5 * SECOND, satellite: 42 }] });
    page.send("play", { playing: true });
    await page.frame(({ lines }) => lines[1].lost === 1);
    page.send("play", { playing: false });
    const paused = await page.frame();
    assert.deepEqual(route(paused), { city: target, latency: null, path: [], broken: path });
    // Nor is there anything to lose in a satellite that is gone: the storm may have been faster than the click.
    const cut = page.send("cut");
    page.send("lose", { losses: [{ after: 0, satellite: path[hop] }] });
    const still = await page.frame();
    assert.deepEqual([page.answers.get(cut), state(still)], [{ gone: null, target }, state(paused)]);
    page.send("speed", { speed: 30 });
    page.send("play", { playing: true });
    assert.equal((await page.frame(({ time }) => time > 6 * SECOND)).lines[1].lost, 2, "the other satellite fails as well");
    await page.stop();
  }
});

await check("what a branch costs is told of the routes, the mode and the moment on display", async () => {
  const page = startWorker({ slow: 5 });
  page.send("play", { playing: true });
  await page.frame(({ time }) => time > SECOND);
  page.send("cut");
  const [{ gone }] = (await page.frame()).answers;
  /** The cities that are further away without the satellite, by the links of the moment and a Dijkstra from the
   * source of the frame. */
  const costs = ({ time, source, lines: [, { begin }] }) => {
    const [whole, without] = [new Map(), new Map([[gone, begin + 1]])].map((lost) => dijkstra(linksAt(time, lost, Math.max(0, Math.floor(time / STEP) - 1)), net.satellites + source));
    const cities = whole.map((_, i) => i).filter((i) => i >= net.satellites && without[i] !== whole[i]);
    const longer = cities.filter((i) => without[i] !== null);
    return { longer: longer.length, cut: cities.length - longer.length, extra: longer.length ? longer.reduce((sum, i) => sum + without[i] - whole[i], 0) / longer.length : 0 };
  };
  // The satellite above Tokyo is on the way of some cities to Tokyo; it moves on, and another one takes over.
  await page.frame(({ comparison }) => comparison?.longer > 0);
  page.send("play", { playing: false });
  const paused = await page.frame();
  assert.deepEqual(paused.comparison, costs(paused), "at rest");
  assert.ok(paused.comparison.longer > 0);
  const told = [];
  for (const name of ["Cairo", "New York", "Sydney", "Tokyo"]) {
    page.send("source", { source: city(name) });
    const frame = await page.frame();
    assert.deepEqual([frame.source, frame.time], [city(name), paused.time]);
    assert.deepEqual(frame.comparison, costs(frame), `from ${name}`);
    told.push(frame.comparison);
  }
  assert.deepEqual(told.at(-1), paused.comparison);
  assert.ok(new Set(told.map((x) => JSON.stringify(x))).size > 1, "it matters where the routes start");
  // Old tables are not compared, in the past there is nothing to compare, and without a branch either.
  for (const [mode, same] of [["refresh", false], ["recompute", true], ["follow", true]]) {
    page.send("mode", { mode });
    assert.deepEqual((await page.frame()).comparison, same ? paused.comparison : null, mode);
  }
  page.send("step", { by: -1 });
  assert.equal((await page.frame()).comparison, null, "one version back");
  page.send("step", { by: 1 });
  assert.deepEqual((await page.frame()).comparison, paused.comparison);
  // While it runs, the first frame after a command has a comparison of its own.
  page.send("play", { playing: true });
  for (const name of ["Cairo", "Tokyo"]) {
    page.send("source", { source: city(name) });
    const frame = await page.frame();
    assert.deepEqual(frame.comparison, costs(frame), `on the way, from ${name}`);
  }
  page.send("discard");
  const { comparison, lines } = await page.frame();
  assert.deepEqual([comparison, lines.length], [null, 1]);
  await page.stop();
});

await check("any commands in any order leave a network that agrees with itself", async () => {
  // Bursts without waiting for a frame; a model of what they mean says what the next frame must show.
  let seed = 489;
  const random = (n) => {
    seed = (Math.imul(seed ^ (seed >>> 15), seed | 1) + 0x6d2b79f5) >>> 0;
    return seed % n;
  };
  const some = [...everywhere, city("Tokyo"), city("Moscow"), city("Cairo")];
  const page = startWorker();
  const model = { source: city("Tokyo"), target: everywhere[0], mode: "follow", speed: 30, playing: false };
  const commands = {
    source: () => ({ source: (model.source = some[random(some.length)]) }),
    target: () => {
      const chosen = some[random(some.length)];
      if (chosen !== model.source) model.target = chosen;
      return { city: chosen };
    },
    mode: () => ({ mode: (model.mode = ["follow", "recompute", "refresh"][random(3)]) }),
    speed: () => ({ speed: (model.speed = [1, 10, 30][random(3)]) }),
    play: () => ({ playing: random(3) > 0 }),
    seek: () => (random(2) ? { time: random(3 * SECOND) } : { by: random(2 * SECOND) - SECOND }),
    open: () => ({ version: random(4000) }),
    step: () => ({ by: random(3) - 1 }),
    show: () => ({ line: random(2) }),
    // None, one or two, or a storm, which breaks most of the ways of an old table.
    lose: () => {
      const [count, first] = [random(2) ? random(3) : 1500, random(net.satellites)];
      return { losses: Array.from({ length: count }, (_, i) => ({ after: i >> 5, satellite: (first + 7 * i) % net.satellites })) };
    },
    cut: () => ({}),
    discard: () => ({}),
    visible: () => ({ visible: true }),
  };
  const names = Object.keys(commands);
  let previous = 0;
  for (let burst = 0; burst < 120; burst++) {
    const sent = [];
    for (let i = random(6); i >= 0; i--) {
      const name = names[random(names.length)];
      const fields = commands[name]();
      sent.push([name, page.send(name, fields), fields]);
      // The city that takes the place of a target which became the source is the network's choice.
      if (model.target === model.source) model.target = null;
    }
    const frame = await page.frame();
    for (const [name, n, { playing }] of sent) {
      if (name === "play") model.playing = playing;
      // The network goes on without the first hop, if there is a route to take it from.
      if (name === "cut" && page.answers.get(n).gone !== null) model.playing = true;
    }
    const { source, target, mode, speed, playing } = frame;
    assert.deepEqual({ source, target: model.target === null ? null : target, mode, speed, playing }, model, `burst ${burst}`);
    model.target = target;
    assert.ok(target !== source && frame.routes.some((r) => r.city === target) && frame.routes.every((r) => r.city !== source));
    assert.ok(frame.routes.every(({ latency, path, broken }) => (latency === null) === (path.length === 0) && (broken === null || latency === null)));
    const line = frame.lines[frame.shown];
    assert.ok(frame.first <= frame.version && frame.version <= frame.last && line.oldest <= frame.time && frame.time <= line.time);
    assert.equal(frame.kept, frame.last - frame.first + 1);
    assert.ok(frame.done > previous && frame.curves.every(({ times, values }) => times.length === values.length));
    previous = frame.done;
  }
  await page.stop();
});

await check("lost satellites branch off, from now or from the past, and the network goes on without them", () => {
  const network = start();
  run(network, 12);
  const undisturbed = start();
  run(undisturbed, 12);
  network.seek(6_100_000);
  // A plane at once, then others one after the other.
  const plane = net.planeOf.flatMap((p, i) => (p === 3 ? [i] : []));
  const losses = [...plane.map((satellite) => ({ after: 0, satellite })), ...[...Array(300).keys()].map((i) => ({ after: 20_000 * i, satellite: 100 + 7 * i }))];
  // The branch begins when the version on display was made.
  const begin = network.main.timeOf(network.version);
  assert.ok(begin > 6_095_000 && begin < 6_100_000);
  network.lose(losses);
  const { branch, main } = network;
  assert.equal(network.shown, 1);
  assert.deepEqual([network.clock, branch.time, branch.begin, main.time], [begin, begin, begin, 12 * SECOND]);
  // The recorded latencies of the common past are its own, those of the known future are not.
  branch.curves.forEach((curve, i) => {
    assert.ok(curve.times.every((time) => time <= branch.time));
    for (const time of [0, 2 * SECOND, begin]) assert.equal(curve.at(time), main.curves[i].at(time));
  });
  assert.equal(network.compare(), null, "the lines are at different moments");
  // The twin's future is computed while the known one waits.
  const { versions } = main;
  run(network, 4);
  assert.equal(main.versions, versions);
  const lost = new Map();
  for (const { after, satellite } of losses) if (!lost.has(satellite)) lost.set(satellite, begin + Math.max(1, after));
  const { nodes, links } = linksOf(branch.head);
  assert.deepEqual(sorted(links), sorted(linksAt(network.clock, lost)));
  const gone = [...lost].filter(([, time]) => time <= network.clock).map(([i]) => i);
  assert.equal(nodes.size, net.nodes - gone.length);
  assert.equal(branch.lostCount, gone.length);
  assert.deepEqual(tableOf(network, branch.table), dijkstra(links, network.source));
  // Both lines run on together, and the one without losses is what it would have been.
  run(network, (16 * SECOND - network.clock) / SECOND);
  run(undisturbed, 4);
  assert.deepEqual([main.time, branch.time], [16 * SECOND, 16 * SECOND]);
  const digest = (n, line) => cg.call("info", { snapshot: n.lines[line].head }).digest;
  assert.equal(digest(network, 0), digest(undisturbed, 0));
  assert.equal(network.check(), 0);
  const [a, b] = [dijkstra(linksOf(main.head).links, network.source), dijkstra(linksOf(branch.head).links, network.source)];
  const ground = a.map((_, i) => i).filter((i) => i >= net.satellites && a[i] !== b[i]);
  const compared = network.compare();
  assert.equal(compared.longer + compared.cut, ground.length);
  assert.ok(Math.abs(compared.extra * compared.longer - ground.reduce((sum, i) => sum + (b[i] === null ? 0 : b[i] - a[i]), 0)) < 1e-6);
  // The branch's past before its beginning is the common past.
  network.seek(3 * SECOND);
  network.table();
  assert.deepEqual(sorted(linksOf(network.view.snapshot).links), sorted(linksAt(3 * SECOND)));
  // A branch of the branch, from a moment when only the first losses had happened. Losing a
  // satellite again changes nothing.
  network.seek(begin + 1);
  network.lose([{ after: 0, satellite: plane[0] }, { after: 0, satellite: 4000 }]);
  assert.equal(network.branch.lostCount, plane.length + (plane.includes(100) ? 0 : 1));
  run(network, 1);
  const few = new Map([...lost].filter(([, time]) => time <= begin + 1));
  few.set(4000, begin + 2);
  assert.deepEqual(sorted(linksOf(network.branch.head).links), sorted(linksAt(network.clock, few)));
  // A branch keeps the older stretches of the history too.
  network.show(0);
  network.seek(14 * SECOND);
  network.lose([{ after: 0, satellite: 4000 }]);
  assert.equal(network.branch.stretches.length, 1);
  network.seek(3 * SECOND);
  network.table();
  assert.deepEqual(sorted(linksOf(network.view.snapshot).links), sorted(linksAt(3 * SECOND)));
  network.discard();
  assert.deepEqual([network.branch, network.shown], [null, 0]);
  network.close();
  undisturbed.close();
  assert.deepEqual(cg.call("handles"), { snapshots: 0, indexes: 0 });
});

await check("a city whose satellites are all gone is cut off, and the comparison says so", () => {
  const network = start();
  run(network, 2);
  const reykjavik = city("Reykjavík");
  const above = net.near(reykjavik, net.positions(2), 200);
  network.lose(above.map((satellite) => ({ after: 0, satellite })));
  run(network, 1);
  const [a, b] = network.lines.map((line) => dijkstra(linksOf(line.head).links, network.source));
  const cities = a.map((_, i) => i).filter((i) => i >= net.satellites);
  const [cut, longer] = [cities.filter((i) => b[i] === null), cities.filter((i) => b[i] !== null && b[i] > a[i])];
  assert.ok(cut.includes(net.satellites + reykjavik));
  const compared = network.compare();
  assert.deepEqual([compared.cut, compared.longer], [cut.length, longer.length]);
  network.close();
});

await check("computing the table anew at every version gives the same routes, version by version", () => {
  const [follow, anew] = [start(), start({ mode: "recompute" })];
  run(follow, 0.4);
  run(anew, 0.4);
  assert.equal(anew.main.versions, follow.main.versions);
  for (const [i, curve] of follow.main.curves.entries()) {
    assert.deepEqual([anew.main.curves[i].times, anew.main.curves[i].values], [curve.times, curve.values]);
  }
  assert.deepEqual(tableOf(anew, anew.main.table), tableOf(follow, follow.main.table));
  // Switching over changes nothing but the work.
  anew.setMode("follow");
  run(anew, 0.6);
  run(follow, 0.6);
  assert.deepEqual(tableOf(anew, anew.main.table), tableOf(follow, follow.main.table));
  follow.close();
  anew.close();
});

/** When the version of a moment was made: at the last change until then. */
function madeAt(time, lost = new Map(), on = net) {
  const gone = [...lost.values()].filter((at) => at <= time);
  for (let step = Math.floor(time / STEP); step >= 0; step--) {
    const events = new Cursor(on, step).next().filter((e) => e.time <= time && ![e.a, e.b].some((node) => (lost.get(node) ?? Infinity) <= e.time));
    const last = Math.max(...events.map((e) => e.time), ...gone);
    if (last > step * STEP) return last;
  }
  return 0;
}

/** What a table is worth that is computed at every multiple of REFRESH and used until the next,
 * worked out apart: the table from scratch for the links of that moment, and the way of every node in
 * it followed through the links of this one. `since` when it was computed is a matter of when the
 * version of `time` was made. `lost` as in `linksAt`. */
const scratch = new Map();
function wornTable(source, time, { on = net, lost = new Map(), since = REFRESH * Math.floor(madeAt(time, lost, on) / REFRESH), links } = {}) {
  const near = (moment) => linksAt(moment, lost, Math.max(0, Math.floor(moment / STEP) - 1), on);
  const then = near(since);
  const gone = (i) => (lost.get(i) ?? Infinity) <= since;
  const name = `${on.nodes} ${source} ${since} ${[...lost.keys()].filter(gone)}`;
  if (!scratch.has(name)) {
    const edits = on.ids.flatMap((id, i) => (gone(i) ? [] : [{ op: "add_node", id }]));
    for (const [link, weight] of then) {
      const [a, b] = link.split(" ").map((i) => on.ids[i]);
      edits.push({ op: "add_edge", u: a, v: b, weight });
    }
    const { snapshot } = cg.call("create", { directed: false, edits, digest: false });
    const { index } = cg.call("index", { snapshot, kind: "shortest_paths", source: on.ids[source] });
    const number = new Map(on.ids.map((id, i) => [id, i]));
    scratch.set(name, new Map(cg.call("index_read", { index }).tree.map(([id, next]) => [number.get(id), number.get(next)])));
    cg.release([snapshot], [index]);
  }
  const next = scratch.get(name);
  const now = links ?? near(time);
  const latency = on.ids.map((_, node) => {
    let far = 0;
    for (; node !== source; node = next.get(node)) {
      const link = next.has(node) ? now.get(key(node, next.get(node))) : undefined;
      if (link === undefined) return null;
      far += link;
    }
    return far;
  });
  return { latency, next, cut: latency.slice(on.satellites).filter((far) => far === null).length };
}

/** Compares all that is on display in the mode "refresh" with that. */
function assertWorn(network, expected, label) {
  const { latency, next, cut } = expected;
  const { net } = network;
  assert.equal(network.outage().cut, cut, `cities cut off ${label}`);
  const field = network.field();
  assert.deepEqual(Array.from(field.latency, (x) => (Number.isNaN(x) ? null : x)), latency, `the table ${label}`);
  for (const { city: c, latency: far, path, broken } of network.routes()) {
    const way = [net.satellites + c];
    while (next.has(way[0])) way.unshift(next.get(way[0]));
    const whole = latency[way.at(-1)] !== null;
    assert.deepEqual([far, path, broken], [latency[way.at(-1)], whole ? way : [], whole || way.length === 1 ? null : way], `${net.ids[way.at(-1)]} ${label}`);
  }
}

await check("a table that is only refreshed now and then is worth the same, watched or looked up later", () => {
  const network = start({ mode: "refresh" });
  // The tables that are due after 15 and 30 seconds come into use with the next changes.
  const [second, third] = [15, 30].map((time) => new Cursor(net, (time * SECOND) / STEP).next()[0].time);
  const moments = [0, 7_448, 9_876_000, 14_999_999, 15_000_000, second - 1, second, second + 1, 22_500_000, 29_999_999, 30_000_000, third, 31_234_567, 44_999_999];
  const watched = new Map();
  for (const time of moments) {
    run(network, (time - network.clock) / SECOND);
    assert.ok(network.clock === time && network.live);
    const expected = wornTable(network.source, time);
    assertWorn(network, expected, `at ${time}`);
    watched.set(time, [expected, network.outage()]);
  }
  assert.deepEqual([0, second, third].map((time) => watched.get(time)[0].cut), [0, 0, 0]);
  assert.ok([9_876_000, 15_000_000, second - 1, 30_000_000, 44_999_999].every((time) => watched.get(time)[0].cut > 5));
  // Somebody who turns the clock back sees the same, and so does somebody who chooses the mode then.
  const late = start();
  run(late, 44.999999);
  late.setMode("refresh");
  for (const time of [...moments].reverse()) {
    for (const n of [network, late]) {
      n.seek(time);
      const [expected, outage] = watched.get(time);
      assertWorn(n, expected, `later at ${time}`);
      assert.deepEqual(n.outage(), outage);
    }
  }
  assert.deepEqual([late.main.aged.curves, late.main.aged.cuts], [network.main.aged.curves, network.main.aged.cuts]);
  // The lines on the timeline and the average agree with samples.
  let sum = 0;
  for (let i = 0; i < 90; i++) {
    const time = 500_000 * i + 250_000;
    const { latency, cut } = wornTable(network.source, time);
    sum += cut / 90 / (net.cities.length - 1);
    assert.equal(network.main.aged.cuts.at(time), cut);
    for (const [k, c] of network.targets.entries()) assert.equal(network.main.aged.curves[k].at(time), latency[net.satellites + c]);
  }
  network.seek(Infinity);
  assert.ok(sum > 0.05 && Math.abs(network.outage().share - sum) < 0.01, `${network.outage().share} against ${sum} from samples`);
  // Another source and another target change it for all of the past.
  network.setTargets([city("Moscow"), city("Cairo")]);
  network.setSource(city("London"));
  network.seek(9_876_000);
  assertWorn(network, wornTable(network.source, 9_876_000), "from London");
  assert.equal(network.main.aged.curves[0].at(31_234_567), wornTable(network.source, 31_234_567).latency[net.satellites + city("Moscow")]);
  // The exact table has followed all the while.
  late.setMode("follow");
  const exact = start();
  run(exact, 44.999999);
  assert.deepEqual([late.outage(), late.check(), network.check()], [null, 0, 0]);
  assert.deepEqual(late.main.curves, exact.main.curves);
  late.seek(9_876_000);
  assert.deepEqual(tableOf(late, late.table()), dijkstra(linksAt(9_876_000), late.source));
  for (const n of [network, late, exact]) n.close();
  assert.deepEqual(cg.call("handles"), { snapshots: 0, indexes: 0 });
});

await check("a table that is refreshed now and then is worth the same where a version outlasts several refreshes", () => {
  // Satellites that stand still above the equator: nothing changes until one of them fails. Some fail together, some
  // when a table is due. The clock goes on in steps of any length, and back now and then.
  const cities = ["Quito", "Bogota", "Kinshasa", "Nairobi", "Singapore", "Jakarta"].map((name) => earth.cities[city(name)]);
  const ring = new Constellation(cities, [{ altitude: 35_793.17, inclination: 0, planes: 1, slots: 36, phase: 0, across: false }]);
  for (const step of [0, 1000, 5000]) assert.deepEqual(new Cursor(ring, step).next(), []);
  let seed = 645;
  const random = () => (seed = (seed * 48_271) % (2 ** 31 - 1)) / 2 ** 31;
  let [looks, stale] = [0, 0];
  for (let round = 0; round < 6; round++) {
    const lost = new Map();
    for (let time = 1; lost.size < 24; ) {
      const way = random();
      if (way < 0.2) time += REFRESH - (time % REFRESH);
      else if (way < 0.9) time += 1 + Math.floor(60 * SECOND * random());
      const satellite = Math.floor(36 * random());
      if (!lost.has(satellite)) lost.set(satellite, time);
    }
    const network = new Network(cg, ring, { source: 0, targets: [1, 2, 3, 4, 5], window: 200 * SECOND, mode: "refresh" });
    network.lose([...lost].map(([satellite, time]) => ({ after: time, satellite })));
    const look = (time) => {
      network.seek(time);
      const expected = wornTable(network.source, time, { on: ring, lost });
      assertWorn(network, expected, `in round ${round} at ${time}, after ${network.line.time}`);
      if (Math.floor(time / REFRESH) - Math.floor(madeAt(time, lost, ring) / REFRESH) < 2) return;
      const exact = dijkstra(linksAt(time, lost, Math.floor(time / STEP) - 1, ring), network.source).slice(ring.satellites, ring.nodes);
      [looks, stale] = [looks + 1, stale + (expected.cut > exact.filter((far) => far === null).length)];
    };
    while (network.clock < Math.max(...lost.values()) + 20 * SECOND) {
      run(network, (random() < 0.2 ? REFRESH - (network.clock % REFRESH) : 1 + Math.floor(50 * SECOND * random() ** 2)) / SECOND);
      const { clock } = network;
      look(clock);
      if (random() < 0.3) look(Math.round(network.line.oldest + random() * (clock - network.line.oldest)));
      network.seek(clock);
    }
    network.close();
  }
  assert.ok(looks > 20 && stale > 5, `${looks} looks at versions that several tables have passed, ${stale} with a city cut off for no other reason`);
  assert.deepEqual(cg.call("handles"), { snapshots: 0, indexes: 0 });
});

await check("an old table is that of examples/constellation.py, and cuts off as many cities, at every quarter of a minute's seconds", () => {
  const { source, period, tables, cut } = parity.old_table;
  assert.equal(period * SECOND, REFRESH);
  const network = start({ mode: "refresh", source: city(source), window: 90 * SECOND });
  run(network, (cut.length - 1) / 4);
  const digests = new Map();
  const digest = (next) => createHash("sha256").update(net.ids.map((id, i) => `${id} ${net.ids[next[i]] ?? "-"}\n`).join("")).digest("hex");
  const seen = cut.map((_, i) => {
    network.seek(i * 250_000);
    const { next } = network.old();
    if (!digests.has(next)) digests.set(next, digest(next));
    assert.equal(digests.get(next), tables[Math.floor(Math.max(0, i - 1) / 60)], `the table at ${i / 4} s`);
    return network.outage().cut;
  });
  assert.deepEqual(seen, cut);
  // Where a table is due, the last version before still has the old one.
  assert.deepEqual([15, 30, 45, 60].map((seconds) => cut[4 * seconds]), [32, 28, 12, 20]);
  network.close();
});

await check("the oldest version that is kept shows the table that was in use then", () => {
  const [network, late] = [start({ mode: "refresh", window: 20 * SECOND }), start({ window: 20 * SECOND })];
  // It is made after 44 seconds, just before a table is due, and just after.
  for (const [time, since] of [[64 * SECOND, 30], [64_999_500, 30], [65 * SECOND, 45]]) {
    for (const n of [network, late]) {
      n.setMode(n === late ? "follow" : "refresh");
      n.seek(Infinity);
      run(n, (time - n.clock) / SECOND);
      n.setMode("refresh");
      n.seek(0);
      assert.ok(n.version === n.main.first && n.clock > time - 20 * SECOND && n.clock < time - 20 * SECOND + 5000);
      const expected = wornTable(n.source, n.clock, { since: since * SECOND });
      assertWorn(n, expected, `in the oldest version at ${time}`);
      assert.equal(n.outage().share, expected.cut / (net.cities.length - 1), "no time has passed there");
      assert.ok(n.main.aged.tables.length <= 3 && n.main.aged.tables[0].due === since * SECOND);
    }
  }
  network.close();
  late.close();
});

await check("a version has one state, whatever was clicked to get there", () => {
  const network = start({ window: 40 * SECOND });
  /** All that the page shows of the version on display. */
  const state = (n) => JSON.stringify([n.version, n.outage(), n.routes(), [...n.field().latency], [...n.field().next], n.change(), n.line.failed(n.version)]);
  // The newest version at rest shows what it shows later, when others have followed: also the same one of
  // two equally fast routes.
  const newest = [];
  for (let i = 0; i < 20; i++) {
    run(network, 0.1);
    for (const mode of ["follow", "refresh"]) {
      network.setMode(mode);
      assert.ok(network.live);
      newest.push([mode, network.version, state(network)]);
    }
    network.setMode("follow");
  }
  run(network, 28);
  for (const [mode, version, was] of newest) {
    network.setMode(mode);
    network.open(version);
    assert.equal(state(network), was, `version ${version}, once the newest`);
  }
  network.setMode("follow");
  network.seek(Infinity);
  run(network, 16);

  /** The states of a version by all ways that lead to it. */
  const states = (n, version, mode = "refresh") => {
    const { line } = n;
    const [from, to] = [line.timeOf(version), version === line.last ? line.time : line.timeOf(version + 1) - 1];
    const ways = {
      "its number": () => n.open(version),
      "its number, twice": () => n.open(version) && n.open(version),
      "one version further": () => n.open(Math.min(line.last, version + 1)) && n.step(version - n.version),
      "one version back": () => n.open(Math.max(line.first, version - 1)) && n.step(version - n.version),
      "the mode chosen there": () => {
        n.setMode(mode === "follow" ? "refresh" : "follow");
        n.open(version);
        n.setMode(mode);
      },
    };
    if (from <= to) {
      ways["the moment it was made"] = () => n.seek(from);
      ways["the last moment before the next one"] = () => n.seek(to);
      ways["that moment, then its number"] = () => (n.seek(to), n.open(version));
    }
    return Object.entries(ways).map(([way, go]) => {
      if (n.mode !== mode) n.setMode(mode);
      n.seek(0);
      go();
      return [way, state(n)];
    });
  };
  const same = (n, version, mode) => {
    const [[, one], ...others] = states(n, version, mode);
    for (const [way, other] of others) assert.equal(other, one, `version ${version} by ${way}`);
    return JSON.parse(one)[1];
  };
  // The tables due after 15, 30 and 45 seconds split no version: version 25,587 was made 286 µs before
  // the first of them and keeps the table that it had, the next one has the new table.
  const { main } = network;
  assert.ok(main.timeOf(25_587) === 14_999_714 && main.timeOf(25_588) > 15 * SECOND);
  assert.deepEqual([same(network, 25_587).cut, same(network, 25_588).cut], [32, 0]);
  for (const time of [30 * SECOND, 45 * SECOND]) for (const by of [-1, 0, 1]) same(network, main.versionAt(time) + by);
  for (const version of [main.first, 18_238, 18_239, 18_240, main.versionAt(22.5 * SECOND), main.last]) {
    same(network, version);
    same(network, version, "follow");
  }
  // So has a branch that starts there: the same versions, made at the same times.
  const branches = [];
  for (const go of [() => network.seek(15 * SECOND), () => network.open(25_587)]) {
    network.setMode("refresh");
    network.show(0);
    network.seek(0);
    go();
    network.lose([{ after: 0, satellite: 100 }, { after: 5_000_000, satellite: 200 }]);
    const begun = [network.clock, state(network)];
    run(network, 0.0002);
    const lost = [network.clock, state(network)];
    run(network, 16);
    const { branch } = network;
    const changes = [];
    branch.changes(25_580, branch.last, (change) => changes.push(change));
    branches.push([begun, lost, network.clock, state(network), changes, branch.aged.curves, branch.aged.cuts, branch.aged.tables.map((t) => [t.due, t.version]), cg.call("info", { snapshot: branch.head }).digest]);
  }
  assert.deepEqual(branches[1], branches[0]);
  assert.deepEqual([branches[0][0][0], JSON.parse(branches[0][0][1])[1].cut], [14_999_714, 32]);
  // On the branch, too; and what both lines have in common is the same on both.
  const { branch } = network;
  assert.deepEqual(branch.aged.tables.map((t) => [t.due, t.version]), [[0, 0], [15 * SECOND, 25_588], [30 * SECOND, branch.versionAt(30 * SECOND)]]);
  for (const version of [25_588, 25_589, branch.versionAt(30 * SECOND), branch.versionAt(30 * SECOND) + 1, branch.last]) same(network, version);
  const [[, there]] = states(network, 25_587);
  network.show(0);
  assert.equal(states(network, 25_587)[0][1], there);
  network.close();
  assert.deepEqual(cg.call("handles"), { snapshots: 0, indexes: 0 });
});
await check("on a branch the old table stays in use, and is computed again when it is due", () => {
  const network = start({ mode: "refresh" });
  run(network, 16);
  // A plane is lost in the microsecond of a refresh. The table is computed after all of its changes:
  // five losses later, the one of the launch is still in use.
  const plane = net.planeOf.flatMap((p, i) => (p === 3 ? [i] : []));
  network.seek(15 * SECOND - 1);
  const { version } = network;
  network.lose(plane.map((satellite) => ({ after: until(network, 15 * SECOND), satellite })));
  run(network, 1);
  assert.deepEqual(network.branch.aged.tables.map((t) => [t.due, t.version]), [[0, 0], [15 * SECOND, version + plane.length]]);
  const five = new Map(plane.slice(0, 5).map((satellite) => [satellite, 15 * SECOND]));
  network.open(version + 5);
  assertWorn(network, wornTable(network.source, 15 * SECOND, { lost: five, since: 0 }), "between two losses");
  // The branch from there loses no more of them, and has its table due in the same microsecond.
  network.lose([{ after: 250_000, satellite: 4000 }]);
  assertWorn(network, wornTable(network.source, 15 * SECOND, { lost: five, since: 0 }), "where the branch begins");
  assert.equal(network.branch.aged.tables.length, 1);
  // Also when somebody chooses the mode there, before the other changes of the microsecond.
  network.setMode("follow");
  network.setMode("refresh");
  assert.equal(network.branch.aged.tables.length, 1);
  assertWorn(network, wornTable(network.source, 15 * SECOND, { lost: five, since: 0 }), "where the mode is chosen");
  run(network, 0.5);
  const lost = new Map([...five, [4000, 15_250_000]]);
  assertWorn(network, wornTable(network.source, 15_500_000, { lost }), "on the branch");
  assert.deepEqual(network.branch.aged.tables.map((t) => t.due), [0, 15 * SECOND]);
  assert.equal(network.check(), 0);
  // Take out the first satellite above Tokyo: all routes through it are cut off at once, until the
  // table is due. The network as it is keeps its own.
  network.discard();
  run(network, 5);
  network.seek(20 * SECOND);
  assert.equal(network.clock, 20 * SECOND);
  const cut = network.outage().cut;
  const { path } = network.routes().find((r) => r.broken === null);
  const through = net.cities.filter((_, c) => network.old().users[path[1]]?.includes(c) && !network.old().missing[c]).length;
  network.lose([{ after: 0, satellite: path[1] }]);
  assert.equal(network.outage().cut, cut, "the same table to begin with");
  const failure = network.branch.begin + 1;
  run(network, 0.000001);
  assert.deepEqual([through > 5, network.outage().cut], [true, cut + through]);
  run(network, 9);
  assertWorn(network, wornTable(network.source, network.clock, { lost: new Map([[path[1], failure]]) }), "before the refresh");
  const before = network.outage().cut;
  run(network, 30.01 - network.clock / SECOND);
  assert.ok(network.outage().cut < 5 && before >= through - 3, `${before}, then ${network.outage().cut}`);
  network.show(0);
  assert.equal(network.clock, 30.01 * SECOND);
  assertWorn(network, wornTable(network.source, network.clock), "on the network as it is");
  // A link that comes back takes its cities back, at its new latency; this happens in no real minute.
  network.seek(29 * SECOND);
  const old = network.old();
  const [a, b] = network.routes().find((r) => r.broken === null).path;
  const [usual, off, far] = [old.users[b].filter((c) => !old.missing[c]), old.cut, old.latency.slice()];
  old.apply({ kind: DISAPPEARS, a, b, latency: 0 });
  assert.equal(old.cut, off + usual.length);
  assert.ok(Number.isNaN(old.field().latency[b]) && usual.every((c) => old.reach(c) === null));
  old.apply({ kind: APPEARS, a: b, b: a, latency: old.links[b] + 60 });
  assert.equal(old.cut, off);
  assert.ok(usual.length > 5 && usual.every((c) => old.reach(c) === far[c] + 60 && old.field().latency[net.satellites + c] === far[c] + 60));
  network.close();
  assert.deepEqual(cg.call("handles"), { snapshots: 0, indexes: 0 });
});

await check("a long run needs no more memory than its window", () => {
  const network = start({ window: 20 * SECOND });
  network.speed = 1000;
  run(network, 60);
  const settled = cg.memoryBytes;
  run(network, 240);
  assert.ok(network.versions > 400_000);
  assert.ok(cg.memoryBytes <= settled + 2 ** 22, `${(cg.memoryBytes - settled) / 2 ** 20} MB more after four minutes`);
  assert.deepEqual(cg.call("handles"), { snapshots: 1 + network.main.stretches.length, indexes: 1 });
  assert.equal(network.check(), 0);
  assert.ok(network.kept > 30_000 && network.kept < 70_000, `${network.kept}`);
  assert.ok(network.main.curves.every((curve) => curve.times.length < 1000));
  // Other targets keep the curves of those that stay.
  const london = network.main.curves[0];
  network.setTargets([city("Moscow"), city("London")]);
  assert.equal(network.main.curves[1], london);
  assert.deepEqual([network.main.curves[0].times, network.routes().length], [[network.main.time], 2]);
  run(network, 5);
  assert.equal(network.main.curves[0].values.at(-1), network.routes()[0].latency);
  // Another source: new tables for the same versions.
  network.setSource(city("London"));
  assert.deepEqual(tableOf(network, network.main.table), dijkstra(linksOf(network.main.head).links, net.satellites + city("London")));
  assert.deepEqual(network.routes().map((route) => route.city), [city("Moscow")]);
  network.close();
});

await check("the time that a table from scratch takes is measured right, also by a coarse clock and with interruptions", () => {
  // A machine that needs a known time for a table and none for anything else, and that stalls
  // now and then; its clock ticks once per millisecond.
  for (const [cost, tick] of [[0.2, 1], [0.55, 1], [0.9, 1], [0.55, 0.1]]) {
    let time = 0;
    let tables = 0;
    const machine = {
      call(name, args) {
        if (name === "index") time += cost + (++tables % 20 ? 0 : 30);
        return cg.call(name, args);
      },
      release: (...handles) => cg.release(...handles),
    };
    const network = new Network(machine, net, { source: city("Tokyo"), targets: [city("London")], now: () => tick * Math.floor(time / tick) });
    for (let i = 0; i < 15; i++) assert.equal(network.check(), 0);
    const { fromScratch } = network.stats;
    assert.ok(Math.abs(fromScratch - 1000 * cost) <= 150 * cost, `${fromScratch} µs instead of ${1000 * cost}`);
    network.close();
  }
});

await check("a step function finds its value by time and forgets only what is over", () => {
  const curve = new Curve();
  for (const [time, value] of [[10, 1], [20, 2], [30, 2], [40, null], [50, 3]]) curve.push(time, value);
  assert.deepEqual([curve.times, curve.values], [[10, 20, 40, 50], [1, 2, null, 3]]);
  assert.deepEqual([9, 10, 19, 20, 39, 40, 1000].map((t) => curve.at(t)), [undefined, 1, 1, 2, 2, null, 3]);
  const copy = curve.before(51);
  assert.deepEqual([curve.before(40).times, curve.before(40).values, curve.before(10).times], [[10, 20], [1, 2], []]);
  curve.trim(55);
  assert.deepEqual([curve.at(55), curve.times.length, copy.times.length], [3, 1, 4]);
  // A few entries are not worth moving all others.
  copy.trim(25);
  assert.deepEqual([copy.at(25), copy.at(45), copy.times.length], [2, null, 4]);
});

await check("the clock shows hours when there are any, and never sixty seconds", () => {
  const texts = [[0, 1], [59.97, 1], [59.97, 0], [60, 1], [119.9, 1], [3599.99, 1], [3600, 0], [4512.34, 1]].map(([seconds, digits]) => clockText(seconds * SECOND, digits));
  assert.deepEqual(texts, ["0:00.0", "0:59.9", "0:59", "1:00.0", "1:59.9", "59:59.9", "1:00:00", "1:15:12.3"]);
});

console.log(`${checks} constellation checks passed`);
