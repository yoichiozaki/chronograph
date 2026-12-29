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
 * which has taken `spent` ms. While it is being prepared, there is no `way` yet, and `look` is a road that the page
 * has asked about meanwhile. */
let job = { run: 0 };
/** Whether the page wants the roads to be tried, and whether the next ones are on their way. */
let [wanted, queued] = [false, false];

const { port1: wake, port2: bell } = new MessageChannel();
wake.onmessage = () => {
  queued = false;
  try {
    slice();
  } catch (error) {
    fail(error);
  }
};

function fail(error) {
  wanted = false;
  postMessage({ type: "error", message: `${error.name}: ${error.message}` });
}

const isDue = () => wanted && job.way && job.done < job.roads.length;

/** Goes on after the messages that are waiting. */
function goOn() {
  if (queued || !isDue()) return;
  queued = true;
  bell.postMessage(0);
}

/** Tries roads until the time is up, and sends what came out. */
function slice() {
  if (!isDue()) return;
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
  goOn();
}

const commands = {
  /** Begins with a town of this `side`, in which the roads `closed` are closed already. If not `go`, it waits for
   * that command with the roads. */
  async start({ run, which, side, closed, wasm, go }) {
    [wanted, job] = [go, { run }];
    if (which === "chronograph" && !engine) engine = await WebAssembly.compile(await (await fetch(new URL(wasm, import.meta.url))).arrayBuffer());
    const cg = which === "chronograph" ? await load(engine) : undefined;
    if (job.run !== run) return; // the page has changed its mind
    const net = town(side);
    const begin = performance.now();
    const way = cg ? new WithChronograph(cg, net) : new ByHand(net);
    for (const road of closed) way.keepClosed(road);
    const { look } = job;
    job = { run, way, roads: net.order.filter((road) => !closed.includes(road)), done: 0, spent: performance.now() - begin };
    postMessage({ type: "ready", run, spent: job.spent });
    if (look !== undefined) commands.look({ run, road: look });
    goOn();
  },
  go() {
    wanted = true;
    goOn();
  },
  stop() {
    wanted = false;
  },
  /** Which places the closed road concerns. */
  look({ run, road }) {
    if (run !== job.run) return;
    if (!job.way) {
      job.look = road;
      return;
    }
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
