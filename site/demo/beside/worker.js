// One side of the page "Side by side": closes every road of the town once and tells the page what that would
// change. The page has two of these workers, one for each way.
//
// SPDX-License-Identifier: MIT OR Apache-2.0

import { load } from "../../playground/chronograph.js";
import { ByHand } from "./by_hand.js";
import { town } from "./town.js";
import { WithChronograph } from "./with_chronograph.js";

/** The page waits this long for an answer at most, and for the next roads, in ms. */
const SLICE = 30;

let engine;
/** What is going on: `run` is its number on the page, `roads` are those to try, the first `done` of them have been,
 * which has taken `spent` ms. */
let job = { run: 0 };
let going = false;

const { port1: wake, port2: bell } = new MessageChannel();
wake.onmessage = () => {
  try {
    slice();
  } catch (error) {
    fail(error);
  }
};

function fail(error) {
  going = false;
  postMessage({ type: "error", message: `${error.name}: ${error.message}` });
}

/** Tries roads until the time is up, sends what came out, and goes on after the messages that are waiting. */
function slice() {
  if (!going) return;
  const { run, way, roads, done } = job;
  const begin = performance.now();
  const [late, lost, delay] = [[], [], []];
  while (job.done < roads.length && performance.now() - begin < SLICE) {
    let [later, never, sum] = [0, 0, 0];
    for (const [, now, then] of way.close(roads[job.done])) {
      // JSON has no infinity: a place that is cut off has the time null there.
      if (then === null || then === Infinity) never++;
      else {
        later++;
        sum += then - now;
      }
    }
    late.push(later);
    lost.push(never);
    delay.push(sum);
    job.done++;
  }
  job.spent += performance.now() - begin;
  const result = { type: "tried", run, from: done, late: Int32Array.from(late), lost: Int32Array.from(lost), delay: Float64Array.from(delay), spent: job.spent };
  postMessage(result, [result.late.buffer, result.lost.buffer, result.delay.buffer]);
  if (job.done < roads.length) bell.postMessage(0);
  else going = false;
}

const commands = {
  /** Begins with a town of this `side`, in which the roads `closed` are closed already. */
  async start({ run, which, side, closed, wasm }) {
    going = false;
    job = { run };
    if (which === "chronograph" && !engine) engine = await WebAssembly.compile(await (await fetch(new URL(wasm, import.meta.url))).arrayBuffer());
    const cg = which === "chronograph" ? await load(engine) : undefined;
    if (job.run !== run) return; // the page has changed its mind
    const net = town(side);
    const begin = performance.now();
    const way = cg ? new WithChronograph(cg, net) : new ByHand(net);
    for (const road of closed) way.keepClosed(road);
    job = { run, way, roads: net.order.filter((road) => !closed.includes(road)), done: 0, spent: performance.now() - begin };
    postMessage({ type: "ready", run, spent: job.spent });
    commands.go();
  },
  go() {
    if (going || !job.way || job.done === job.roads.length) return;
    going = true;
    bell.postMessage(0);
  },
  stop() {
    going = false;
  },
  /** Which places the closed road concerns. */
  look({ run, road }) {
    if (run !== job.run || !job.way) return;
    const changes = job.way.close(road).map(([place, now, then]) => [Number(place), now, then === Infinity ? null : then]);
    postMessage({ type: "seen", run, road, changes: changes.sort(([a], [b]) => a - b) });
  },
};

onmessage = async ({ data }) => {
  try {
    await commands[data.type](data);
  } catch (error) {
    fail(error);
  }
};
