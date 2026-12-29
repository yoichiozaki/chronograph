// Tests of the page "Side by side" below its surface: the town, and that both ways to answer "what if this road
// were closed?" agree with each other and with a computation that shares nothing with them.
//   node tests/site/beside.mjs [path/to/chronograph_wasm.wasm]

import assert from "node:assert/strict";
import { readFile } from "node:fs/promises";
import { load } from "../../site/playground/chronograph.js";
import { ByHand } from "../../site/demo/beside/by_hand.js";
import { town } from "../../site/demo/beside/town.js";
import { WithChronograph } from "../../site/demo/beside/with_chronograph.js";

const wasm = await readFile(process.argv[2] ?? "target/wasm32-unknown-unknown/wasm/chronograph_wasm.wasm");
let checks = 0;
const check = async (label, fn) => {
  await fn();
  checks += 1;
  console.log(`ok - beside: ${label}`);
};

/** The times from the station, by going over all roads until nothing changes any more. */
function relaxed({ places, roads, station }, closed) {
  const times = new Array(places).fill(Infinity);
  times[station] = 0;
  for (let changed = true; changed; ) {
    changed = false;
    roads.forEach(([a, b, time], road) => {
      if (closed.has(road)) return;
      for (const [from, to] of [[a, b], [b, a]]) {
        if (times[from] + time < times[to]) [times[to], changed] = [times[from] + time, true];
      }
    });
  }
  return times;
}
/** What `close` returns, in one form: by place, and `null` for "never". */
const plain = (changes) => changes.map(([place, now, then]) => [Number(place), now, then === Infinity ? null : then]).sort(([a], [b]) => a - b);

await check("a town is the same each time, in one piece, with bridges only at some avenues", async () => {
  for (const side of [20, 40, 100]) {
    const net = town(side);
    assert.deepEqual(town(side).roads, net.roads);
    assert.equal(net.places, side * side);
    assert.ok(net.roads.length > 1.6 * net.places && net.roads.length < 2 * net.places);
    assert.ok(relaxed(net, new Set()).filter(Number.isFinite).length > 0.99 * net.places);
    assert.equal(net.bridges.length, side / 20);
    // Without its bridges the town falls into two parts of some size.
    const reached = relaxed(net, new Set(net.bridges)).filter(Number.isFinite).length;
    assert.ok(reached > 0.3 * net.places && reached < 0.7 * net.places, `${reached}`);
    assert.deepEqual([...net.order].sort((a, b) => a - b), [...net.roads.keys()]);
  }
});

await check("roads have names", async () => {
  const net = town(40);
  assert.deepEqual(net.bridges.map(net.name).sort(), ["Bridge on 11th Avenue", "Bridge on 31st Avenue"]);
  assert.equal(net.name(0), "1st Street, 1st to 2nd Avenue");
  const names = [...net.roads.keys()].map(net.name);
  assert.equal(new Set(names).size, names.length);
  assert.ok(names.includes("21st Avenue, 22nd to 23rd Street"));
});

for (const [side, closed] of [[20, 0], [20, 3], [40, 1]]) {
  await check(`${side} by ${side}, ${closed} roads closed already: both ways agree about every road`, async () => {
    const net = town(side);
    const gone = net.bridges.slice(0, 1).concat([...net.order].slice(5, 5 + closed)).slice(0, closed);
    const [hand, engine] = [new ByHand(net), new WithChronograph(await load(wasm), net)];
    for (const road of gone) for (const way of [hand, engine]) way.keepClosed(road);
    const before = relaxed(net, new Set(gone));
    let [concerned, cut] = [0, 0];
    for (const road of net.roads.keys()) {
      if (gone.includes(road)) continue;
      const found = plain(hand.close(road));
      assert.deepEqual(plain(engine.close(road)), found, net.name(road));
      concerned += found.length;
      cut += found.filter(([, , then]) => then === null).length;
      if (road % 97 === 0 || net.bridges.includes(road)) {
        const after = relaxed(net, new Set([...gone, road]));
        const expected = after.flatMap((then, place) => (then === before[place] ? [] : [[place, before[place], then === Infinity ? null : then]]));
        assert.deepEqual(found, expected, net.name(road));
      }
    }
    assert.ok(concerned > net.places && (side < 40 || cut > 0), `${concerned} ${cut}`);
    // Nothing is left behind: only the town and its times, for each version that stays.
    assert.deepEqual(engine.cg.call("handles"), { snapshots: 1 + gone.length, indexes: 1 + gone.length });
  });
}

// What a worker has around it.
const sent = [];
Object.assign(globalThis, { onmessage: null, postMessage: (message) => sent.push(message), fetch: async () => ({ arrayBuffer: async () => wasm }) });
await import("../../site/demo/beside/worker.js");
const tell = (data) => globalThis.onmessage({ data });
const pause = (ms) => new Promise((resolve) => setTimeout(resolve, ms));
const until = async (isTrue) => {
  for (let i = 0; !isTrue(); i++) {
    assert.ok(i < 1000, JSON.stringify(sent.map(({ type }) => type)));
    await pause(10);
  }
};
const types = () => sent.map(({ type }) => type);

for (const which of ["hand", "chronograph"]) {
  await check(`${which}: a pause and a question that come while a worker gets ready are not lost`, async () => {
    const net = town(20);
    const road = net.bridges[0];
    sent.length = 0;
    const begun = tell({ type: "start", run: 1, which, side: 20, closed: [], wasm: "engine.wasm", go: true });
    tell({ type: "stop" });
    tell({ type: "look", run: 1, road });
    await begun;
    await pause(50);
    assert.deepEqual(types(), ["ready", "seen"]);
    assert.equal(sent[1].road, road);
    assert.ok(sent[1].changes.length > 10);

    // Whatever is pressed: each road is tried once.
    sent.length = 0;
    for (const type of ["go", "stop", "go", "go", "stop", "go"]) tell({ type });
    const tried = () => sent.filter(({ type }) => type === "tried");
    await until(() => tried().reduce((sum, { late }) => sum + late.length, 0) >= net.roads.length);
    await pause(50);
    let next = 0;
    for (const { from, late } of tried()) {
      assert.equal(from, next);
      next += late.length;
    }
    assert.equal(next, net.roads.length);
    tell({ type: "go" });
    await pause(20);
    assert.equal(tried().at(-1).from + tried().at(-1).late.length, next);
  });

  await check(`${which}: a page that nobody sees yet waits, and the last town counts`, async () => {
    sent.length = 0;
    const first = tell({ type: "start", run: 2, which, side: 20, closed: [], wasm: "engine.wasm", go: false });
    const second = tell({ type: "start", run: 3, which, side: 20, closed: [], wasm: "engine.wasm", go: false });
    await Promise.all([first, second]);
    await pause(50);
    assert.deepEqual(sent.map(({ type, run }) => [type, run]).at(-1), ["ready", 3]);
    assert.ok(!types().includes("tried"));
    tell({ type: "go" });
    await until(() => types().includes("tried"));
    assert.ok(sent.every(({ type, run }) => type !== "tried" || run === 3));
    tell({ type: "stop" });
    await pause(50);
  });
}

console.log(`${checks} checks passed`);
process.exit(0); // the channel of the worker stays open
