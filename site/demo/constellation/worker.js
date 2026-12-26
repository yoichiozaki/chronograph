// The engine side of the Constellation demo: runs the network in a worker, as fast as the clock
// asks for and the machine allows, and sends the page what it draws.
//
// SPDX-License-Identifier: MIT OR Apache-2.0

import { load } from "../../playground/chronograph.js";
import { Constellation } from "./orbits.js";
import { Network } from "./network.js";

/** Real time per round of work, in ms: commands from the page wait no longer than this. */
const ROUND = 10;
/** Pause between rounds, in ms, when the network keeps up with the clock. */
const REST = 7;
/** The whole route table is sent at most this often, and the curves too, in ms. */
const TABLE = 90;
const CURVES = 40;
/** The branch is compared with the network as it is, and all tables with new ones, this often. */
const COMPARE = 200;
const CHECK = 1000;
/** While the network stands still, the page gets this many versions before and after the one on
 * display. */
const AROUND = 64;

let cg;
let network;
/** The target whose latency the timeline shows, as an index into `network.targets`. */
let target = 0;
let visible = true;
/** The page has drawn the last frame. */
let ready = true;
const sent = { table: 0, curves: 0, compare: 0, check: 0, versions: 0, time: 0, rate: 0 };
let changed = true;
let last = performance.now();
let comparison = null;

const now = () => performance.now();
const { port1: wake, port2: bell } = new MessageChannel();
let ringing = false;
/** Runs `round` again after the messages that are waiting, or after a pause. */
function next(pause = 0) {
  if (ringing) return;
  ringing = true;
  if (pause) setTimeout(() => bell.postMessage(0), pause);
  else bell.postMessage(0);
}
wake.onmessage = () => {
  ringing = false;
  try {
    round();
  } catch (error) {
    fail(error);
  }
};

function fail(error) {
  network = undefined;
  postMessage({ type: "error", message: `${error.name}: ${error.message}` });
}

function round() {
  if (network === undefined) return;
  const time = now();
  const elapsed = Math.min(120, time - last);
  last = time;
  const working = network.playing && visible;
  if (working) network.tick(elapsed, ROUND);
  if (working && network.live) {
    if (time - sent.check > CHECK) {
      network.check();
      sent.check = time;
    }
    if (time - sent.compare > COMPARE) {
      comparison = network.compare();
      sent.compare = time;
    }
  }
  if (ready && (working || changed) && visible) frame();
  if (working) next(now() - time < ROUND / 2 ? REST : 0);
}

function frame() {
  const time = now();
  const { line } = network;
  const message = {
    type: "frame",
    time: network.clock,
    version: network.version,
    first: line.first,
    last: line.last,
    live: network.live,
    playing: network.playing,
    speed: network.speed,
    achieved: network.achieved,
    mode: network.mode,
    source: network.sourceCity,
    target: network.targets[target],
    shown: network.shown,
    lines: network.lines.map((l) => ({
      time: l.time,
      oldest: l.oldest,
      begin: l.begin,
      lost: l.failed(l === line ? network.version : l.versionAt(network.clock), network.clock),
    })),
    routes: network.routes(),
    outage: network.outage(),
    versions: network.versions,
    kept: network.kept,
    memory: cg.memoryBytes,
    stats: { ...network.stats },
    opened: network.view?.opened ?? null,
    comparison: network.branch !== null && network.live ? comparison : null,
  };
  if (!network.playing) [message.change, message.around] = [network.change(), network.around(AROUND)];
  const transfer = [];
  if (changed || time - sent.table > TABLE) {
    message.table = network.field();
    message.lost = line.losses.length ? lost(line) : null;
    transfer.push(message.table.latency.buffer, message.table.next.buffer);
    sent.table = time;
  }
  if (changed || time - sent.curves > CURVES) {
    message.curves = network.lines.map((l) => {
      const { times, values } = (l.aged ?? l).curves[target];
      return { times: times.slice(), values: values.slice() };
    });
    message.activity = [...network.activity];
    sent.curves = time;
  }
  // Versions per second of real time, over about half a second.
  const passed = time - sent.time;
  if (passed > 0 && passed < 1000) sent.rate += ((1000 * (network.versions - sent.versions)) / passed - sent.rate) * Math.min(1, passed / 400);
  else sent.rate = 0;
  [sent.versions, sent.time] = [network.versions, time];
  message.rate = network.playing ? sent.rate : 0;
  message.flashes = new Uint16Array(network.flashes);
  network.flashes.length = 0;
  transfer.push(message.flashes.buffer);
  [changed, ready] = [false, false];
  postMessage(message, transfer);
}

/** Which satellites are lost in the version on display (1), by number. */
function lost(line) {
  const out = new Uint8Array(network.net.satellites);
  for (const { satellite } of line.losses.slice(0, line.failed(network.version, network.clock))) out[satellite] = 1;
  return out;
}

const commands = {
  async start({ cities, source, targets, seconds, engine }) {
    cg = await load(new URL(engine, import.meta.url));
    network = new Network(cg, new Constellation(cities), { source, targets, window: seconds * 1e6 });
    postMessage({ type: "ready" });
  },
  play({ playing }) {
    network.playing = playing;
    last = now();
  },
  speed({ speed }) {
    network.speed = speed;
  },
  mode({ mode }) {
    network.setMode(mode);
  },
  source({ source }) {
    network.setSource(source);
    target = Math.min(target, network.targets.length - 1);
  },
  target({ city }) {
    // A city that is not in the list takes the last place.
    if (!network.targets.includes(city)) network.setTargets([...network.targetCities.slice(0, -1), city]);
    target = network.targets.indexOf(city);
  },
  seek({ time }) {
    network.seek(time);
  },
  open({ version }) {
    network.open(version);
  },
  step({ by }) {
    network.open(network.version + by);
  },
  show({ line }) {
    network.show(line);
  },
  lose({ losses }) {
    comparison = null;
    network.lose(losses);
  },
  discard() {
    network.discard();
  },
  visible({ visible: on }) {
    visible = on;
    last = now();
  },
  drawn() {
    ready = true;
  },
};

onmessage = async ({ data }) => {
  try {
    if (data.type !== "start" && network === undefined) return;
    await commands[data.type](data);
    if (data.type !== "drawn") changed = true;
    next();
  } catch (error) {
    fail(error);
  }
};